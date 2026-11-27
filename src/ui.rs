use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap,
};

use crate::app::{
    ActiveBackend, AppState, FocusArea, ListHitbox, MainViewKind, ModalState, SearchScope,
    Section, UiLayout, format_ms,
};
use crate::audio::PlaybackStatus;
use crate::theme::ResolvedTheme;

pub fn render(frame: &mut Frame, app: &AppState) {
    let t = &app.theme;
    let prev = app.ui_layout.get();
    let mut layout = UiLayout {
        main_view: Some(current_main_view(app)),
        ..UiLayout::default()
    };

    if t.bg != Color::Reset {
        frame.render_widget(Block::default().style(Style::default().bg(t.bg)), frame.area());
    }

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header
            Constraint::Min(10),   // Shell body
            Constraint::Length(4), // Transport deck
        ])
        .split(frame.area());

    render_header(frame, root[0], app, t);
    render_body(frame, root[1], app, t, &prev, &mut layout);
    render_player_bar(frame, root[2], app, t);

    if let Some(ref modal) = app.modal {
        render_modal(frame, frame.area(), app, modal, t, &prev, &mut layout);
    }

    app.ui_layout.set(layout);
}

fn current_main_view(app: &AppState) -> MainViewKind {
    match app.section {
        Section::Playlists => match app.opened_playlist {
            Some((ref pl, _)) => MainViewKind::OpenedPlaylist(pl.id),
            None => MainViewKind::Section(Section::Playlists),
        },
        Section::Following => match app.opened_artist {
            Some((ref u, _)) => MainViewKind::OpenedArtist(u.id),
            None => MainViewKind::Section(Section::Following),
        },
        Section::Search => MainViewKind::SearchScope(app.search_scope),
        sec => MainViewKind::Section(sec),
    }
}

fn hitbox_from_rect(rect: Rect, offset: usize) -> ListHitbox {
    ListHitbox {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
        offset,
    }
}

fn render_rule(frame: &mut Frame, area: Rect, color: Color, bg: Color) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let rule = "─".repeat(area.width as usize);
    frame.render_widget(
        Paragraph::new(rule).style(Style::default().fg(color).bg(bg)),
        area,
    );
}

fn render_selectable_list(
    frame: &mut Frame,
    area: Rect,
    items: Vec<ListItem<'_>>,
    block: Block<'_>,
    selected: usize,
    initial_offset: usize,
    theme: &ResolvedTheme,
) -> ListHitbox {
    let inner = block.inner(area);
    let mut state = ListState::default();
    *state.offset_mut() = initial_offset;
    if !items.is_empty() {
        state.select(Some(selected.min(items.len() - 1)));
    }
    let list = List::new(items)
        .block(block)
        .highlight_symbol("▎ ")
        .highlight_style(
            Style::default()
                .bg(theme.selected_bg)
                .fg(theme.text),
        );
    frame.render_stateful_widget(list, area, &mut state);
    hitbox_from_rect(inner, state.offset())
}

fn render_header(frame: &mut Frame, area: Rect, app: &AppState, t: &ResolvedTheme) {
    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(t.border))
        .padding(Padding::new(2, 2, 1, 0))
        .style(Style::default().bg(t.bg));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let left = match app.me {
        Some(ref u) => Line::from(vec![
            Span::styled("■ ", Style::default().fg(t.accent)),
            Span::styled(
                "SoundCloud",
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  @{}", sanitize_terminal_text(&u.username, "user")),
                Style::default().fg(t.text_secondary),
            ),
        ]),
        None => Line::from(vec![
            Span::styled("■ ", Style::default().fg(t.accent)),
            Span::styled(
                "SoundCloud",
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled("  Guest  [A] Sign in", Style::default().fg(t.text_muted)),
        ]),
    };

    let right = if let Some(toast) = app.active_toast() {
        Line::from(Span::styled(
            sanitize_terminal_text(toast, ""),
            Style::default().fg(t.warning),
        ))
    } else {
        let mut spans = Vec::new();
        if app.is_loading {
            spans.push(Span::styled("Syncing  ", Style::default().fg(t.accent)));
        }
        if app.bridge_running {
            spans.push(Span::styled("CDP Bridge  ", Style::default().fg(t.warning)));
        }
        spans.push(Span::styled("[/] Search  [?] Help", Style::default().fg(t.text_muted)));
        Line::from(spans)
    };

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(24), Constraint::Min(24)])
        .split(inner);
    frame.render_widget(Paragraph::new(left), cols[0]);
    frame.render_widget(Paragraph::new(right).alignment(Alignment::Right), cols[1]);
}

fn render_body(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    t: &ResolvedTheme,
    prev: &UiLayout,
    layout: &mut UiLayout,
) {
    let cols = if app.show_inspector && area.width >= 105 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(20),
                Constraint::Min(44),
                Constraint::Length(38),
            ])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(20), Constraint::Min(40)])
            .split(area)
    };

    render_sidebar(frame, cols[0], app, t, prev, layout);
    render_main(frame, cols[1], app, t, prev, layout);
    if cols.len() > 2 {
        render_inspector(frame, cols[2], app, t);
    }
}

fn render_sidebar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    t: &ResolvedTheme,
    prev: &UiLayout,
    layout: &mut UiLayout,
) {
    let focused = app.focus == FocusArea::Sidebar;
    let shell = Block::default()
        .borders(Borders::RIGHT)
        .border_style(Style::default().fg(t.border))
        .padding(Padding::new(1, 1, 0, 0))
        .style(Style::default().bg(t.sidebar_bg));
    let inner = shell.inner(area);
    frame.render_widget(shell, area);
    layout.sidebar_area = hitbox_from_rect(area, 0);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Panel heading aligned with Main
            Constraint::Length(1), // Hairline rule
            Constraint::Min(3),    // Categories
        ])
        .split(inner);

    let heading = if focused {
        Line::from(vec![
            Span::styled("■ ", Style::default().fg(t.accent)),
            Span::styled(
                "Library",
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            ),
        ])
    } else {
        Line::from(Span::styled(
            "  Library",
            Style::default().fg(t.text_muted),
        ))
    };
    frame.render_widget(Paragraph::new(heading), chunks[0]);
    render_rule(
        frame,
        chunks[1],
        if focused { t.border_focus } else { t.border },
        t.sidebar_bg,
    );

    let items: Vec<ListItem> = Section::ALL
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let active = *s == app.section;
            let name_style = if active {
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(t.text_secondary)
            };
            ListItem::new(Line::from(vec![
                Span::styled(format!("{} ", i + 1), Style::default().fg(t.text_muted)),
                Span::styled(s.name(), name_style),
            ]))
        })
        .collect();

    let list_block = Block::default().style(Style::default().bg(t.sidebar_bg));
    layout.sidebar = render_selectable_list(
        frame,
        chunks[2],
        items,
        list_block,
        app.sidebar_index,
        prev.sidebar.offset,
        t,
    );
}

fn render_main(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    t: &ResolvedTheme,
    prev: &UiLayout,
    layout: &mut UiLayout,
) {
    let focused = app.focus == FocusArea::Main;
    let main_offset = if prev.main_view == layout.main_view {
        prev.main_inner.offset
    } else {
        0
    };
    layout.main_area = hitbox_from_rect(area, 0);

    let shell = Block::default()
        .padding(Padding::new(2, 2, 0, 0))
        .style(Style::default().bg(t.bg));
    let inner = shell.inner(area);
    frame.render_widget(shell, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Section header row (contains [<- Back] when nested)
            Constraint::Length(1), // Hairline divider
            Constraint::Min(3),    // List content
            Constraint::Length(1), // Quiet bottom keycap strip
        ])
        .split(inner);

    let (title_line, meta_right, hints) = main_section_chrome(app, t, focused);
    render_heading_bar(frame, chunks[0], title_line, &meta_right, t);
    render_rule(
        frame,
        chunks[1],
        if focused { t.border_focus } else { t.border },
        t.bg,
    );

    layout.main_inner = match app.section {
        Section::Stream => render_track_list(
            frame,
            chunks[2],
            &app.stream_tracks,
            app.stream_sel,
            main_offset,
            app,
            t,
        ),
        Section::Discover => render_track_list(
            frame,
            chunks[2],
            &app.discover_tracks,
            app.discover_sel,
            main_offset,
            app,
            t,
        ),
        Section::Likes => render_track_list(
            frame,
            chunks[2],
            &app.likes_tracks,
            app.likes_sel,
            main_offset,
            app,
            t,
        ),
        Section::History => render_track_list(
            frame,
            chunks[2],
            &app.history_tracks,
            app.history_sel,
            main_offset,
            app,
            t,
        ),
        Section::Queue => render_track_list(
            frame,
            chunks[2],
            &app.queue,
            app.queue_sel,
            main_offset,
            app,
            t,
        ),
        Section::Playlists => render_playlists(frame, chunks[2], app, t, main_offset),
        Section::Following => render_following(frame, chunks[2], app, t, main_offset),
        Section::Search => render_search(frame, chunks[2], app, t, main_offset),
        Section::Settings => render_settings(frame, chunks[2], app, t, main_offset),
    };

    render_keycap_bar(frame, chunks[3], &hints, t);
}

fn main_section_chrome(
    app: &AppState,
    t: &ResolvedTheme,
    focused: bool,
) -> (Line<'static>, String, Vec<(&'static str, &'static str)>) {
    let dot = if focused {
        Span::styled("■ ", Style::default().fg(t.accent))
    } else {
        Span::styled("  ", Style::default().fg(t.text_muted))
    };
    let heading_style = if focused {
        Style::default().fg(t.text).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(t.text_secondary)
    };

    match app.section {
        Section::Stream => (
            Line::from(vec![dot, Span::styled("Stream", heading_style)]),
            count_suffix(app.stream_tracks.len(), "track"),
            vec![
                ("Click/Enter", "Play"),
                ("l", "Like"),
                ("a", "+Playlist"),
                ("q", "Queue"),
                ("M", "Load more"),
            ],
        ),
        Section::Discover => (
            Line::from(vec![
                dot,
                Span::styled(
                    format!("Discover · {}", app.discover_mode.label()),
                    heading_style,
                ),
            ]),
            count_suffix(app.discover_tracks.len(), "track"),
            vec![
                ("Click/Enter", "Play"),
                ("Tab", "Switch chart"),
                ("l", "Like"),
                ("a", "+Playlist"),
            ],
        ),
        Section::Likes => (
            Line::from(vec![dot, Span::styled("Likes", heading_style)]),
            count_suffix(app.likes_tracks.len(), "track"),
            vec![
                ("Click/Enter", "Play"),
                ("l", "Unlike"),
                ("a", "+Playlist"),
                ("M", "Load more"),
            ],
        ),
        Section::Playlists => {
            if let Some((ref pl, ref tracks)) = app.opened_playlist {
                let pl_title = sanitize_terminal_text(&pl.title, "Playlist");
                // `[<- Back]` sits right at main_area.x + 2 so top-row mouse Back hit-testing stays exact.
                let line = Line::from(vec![
                    Span::styled("[<- Back]", Style::default().fg(t.text_secondary)),
                    Span::raw("  "),
                    Span::styled(pl_title, heading_style),
                ]);
                (
                    line,
                    count_suffix(tracks.len(), "track"),
                    vec![
                        ("Click/Enter", "Play"),
                        ("d", "Remove"),
                        ("Esc/RClick", "Back"),
                    ],
                )
            } else {
                (
                    Line::from(vec![dot, Span::styled("Playlists", heading_style)]),
                    count_suffix(app.playlists.len(), "playlist"),
                    vec![
                        ("Click/Enter", "Open"),
                        ("N", "New playlist"),
                        ("M", "Load more"),
                    ],
                )
            }
        }
        Section::Following => {
            if let Some((ref artist, ref tracks)) = app.opened_artist {
                let uname = sanitize_terminal_text(&artist.username, "Artist");
                let line = Line::from(vec![
                    Span::styled("[<- Back]", Style::default().fg(t.text_secondary)),
                    Span::raw("  "),
                    Span::styled(format!("@{uname}"), heading_style),
                ]);
                (
                    line,
                    count_suffix(tracks.len(), "track"),
                    vec![("Click/Enter", "Play"), ("Esc/RClick", "Back")],
                )
            } else {
                (
                    Line::from(vec![dot, Span::styled("Following", heading_style)]),
                    count_suffix(app.following.len(), "artist"),
                    vec![
                        ("Click/Enter", "Open"),
                        ("f", "Unfollow"),
                        ("M", "Load more"),
                    ],
                )
            }
        }
        Section::History => (
            Line::from(vec![dot, Span::styled("History", heading_style)]),
            count_suffix(app.history_tracks.len(), "track"),
            vec![
                ("Click/Enter", "Play"),
                ("l", "Like"),
                ("M", "Load more"),
            ],
        ),
        Section::Search => {
            let query = if app.search_query.is_empty() {
                "Search".to_string()
            } else {
                format!("Search · \"{}\"", app.search_query)
            };
            let len = match app.search_scope {
                SearchScope::Tracks => app.search_tracks.len(),
                SearchScope::Playlists => app.search_playlists.len(),
                SearchScope::Users => app.search_users.len(),
            };
            (
                Line::from(vec![
                    dot,
                    Span::styled(query, heading_style),
                    Span::styled(
                        format!("  {}", app.search_scope.label()),
                        Style::default().fg(t.text_muted),
                    ),
                ]),
                count_suffix(len, "result"),
                vec![
                    ("/", "New search"),
                    ("Tab", "Scope"),
                    ("Click/Enter", "Select"),
                    ("M", "More"),
                ],
            )
        }
        Section::Queue => (
            Line::from(vec![dot, Span::styled("Queue", heading_style)]),
            count_suffix(app.queue.len(), "track"),
            vec![
                ("Click/Enter", "Jump to track"),
                ("d", "Remove"),
                ("C", "Clear"),
            ],
        ),
        Section::Settings => (
            Line::from(vec![dot, Span::styled("Settings", heading_style)]),
            format!("{} items", app.settings_count()),
            vec![("Click/Enter", "Toggle / edit"), ("Space", "Toggle")],
        ),
    }
}

fn count_suffix(count: usize, noun: &str) -> String {
    if count == 0 {
        String::new()
    } else if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

fn render_heading_bar(
    frame: &mut Frame,
    area: Rect,
    left: Line<'_>,
    right: &str,
    t: &ResolvedTheme,
) {
    if right.is_empty() || area.width < 24 {
        frame.render_widget(Paragraph::new(left), area);
        return;
    }
    let rw = (right.chars().count() as u16 + 1).min(area.width / 2);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(rw)])
        .split(area);
    frame.render_widget(Paragraph::new(left), cols[0]);
    frame.render_widget(
        Paragraph::new(Span::styled(right, Style::default().fg(t.text_muted)))
            .alignment(Alignment::Right),
        cols[1],
    );
}

fn render_keycap_bar(
    frame: &mut Frame,
    area: Rect,
    hints: &[(&str, &str)],
    t: &ResolvedTheme,
) {
    let mut spans = Vec::new();
    for (idx, (key, label)) in hints.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw("   "));
        }
        spans.push(Span::styled(
            format!("[{key}]"),
            Style::default().fg(t.text_secondary),
        ));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(t.text_muted),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_track_list(
    frame: &mut Frame,
    area: Rect,
    tracks: &[crate::sc::models::Track],
    selected: usize,
    initial_offset: usize,
    app: &AppState,
    t: &ResolvedTheme,
) -> ListHitbox {
    if tracks.is_empty() {
        let msg = if app.me.is_none()
            && matches!(
                app.section,
                Section::Stream | Section::Likes | Section::History
            ) {
            "Not signed in.\n\nPress [A] to paste an oauth_token or open Settings -> Sign in via browser."
        } else {
            "No tracks loaded."
        };
        let p = Paragraph::new(msg)
            .wrap(Wrap { trim: true })
            .block(Block::default().padding(Padding::new(0, 0, 1, 0)))
            .style(Style::default().fg(t.text_muted));
        frame.render_widget(p, area);
        return ListHitbox::default();
    }

    let current_id = app.current_track.as_ref().map(|tr| tr.id);
    let show_liked_marker = app.section != Section::Likes;
    let inner_w = area.width as usize;

    let items: Vec<ListItem> = tracks
        .iter()
        .enumerate()
        .map(|(idx, tr)| {
            let is_playing = Some(tr.id) == current_id;
            let liked = show_liked_marker && app.liked_ids.contains(&tr.id);

            let (state_glyph, state_color) = if is_playing {
                ("▶ ", t.accent)
            } else if liked {
                ("♥ ", t.accent_soft)
            } else {
                ("  ", t.text_muted)
            };

            let tag_text = if tr.is_drm_locked() {
                " DRM"
            } else if tr.is_snipped_preview_only() {
                " 30s"
            } else {
                ""
            };
            let dur_str = format_ms(tr.display_duration_ms());
            let right_col = format!("{dur_str:>7}{tag_text:<4}");

            let title_raw = sanitize_terminal_text(
                &tr.title,
                if tr.permalink.is_empty() {
                    "untitled"
                } else {
                    &tr.permalink
                },
            );
            let artist_raw = sanitize_terminal_text(tr.artist_name(), "Artist");

            // Reserve 2 (highlight) + 4 (index) + 2 (state) + 1 (gap) + right_col
            let fixed = 9 + right_col.chars().count();
            let text_budget = inner_w.saturating_sub(fixed);
            let (title_fit, artist_fit, pad) =
                fit_title_and_artist(&title_raw, &artist_raw, text_budget);

            let title_style = if is_playing {
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(t.text)
            };

            let mut spans = vec![
                Span::styled(format!("{:>3} ", idx + 1), Style::default().fg(t.text_muted)),
                Span::styled(state_glyph, Style::default().fg(state_color)),
                Span::styled(title_fit, title_style),
            ];
            if !artist_fit.is_empty() {
                spans.push(Span::styled(
                    format!(" — {artist_fit}"),
                    Style::default().fg(t.text_secondary),
                ));
            }
            if pad > 0 {
                spans.push(Span::raw(" ".repeat(pad)));
            }
            spans.push(Span::raw(" "));
            spans.push(Span::styled(
                format!("{dur_str:>7}"),
                Style::default().fg(if is_playing { t.accent } else { t.text_muted }),
            ));
            if !tag_text.is_empty() {
                let tag_color = if tr.is_drm_locked() {
                    t.warning
                } else {
                    t.text_muted
                };
                spans.push(Span::styled(tag_text, Style::default().fg(tag_color)));
            } else {
                spans.push(Span::raw("    "));
            }

            ListItem::new(Line::from(spans))
        })
        .collect();

    render_selectable_list(
        frame,
        area,
        items,
        Block::default().style(Style::default().bg(t.bg)),
        selected,
        initial_offset,
        t,
    )
}

fn render_playlists(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    t: &ResolvedTheme,
    initial_offset: usize,
) -> ListHitbox {
    if let Some((_, ref tracks)) = app.opened_playlist {
        return render_track_list(
            frame,
            area,
            tracks,
            app.playlist_tracks_sel,
            initial_offset,
            app,
            t,
        );
    }

    if app.playlists.is_empty() {
        let msg = if app.me.is_none() {
            "Sign in (press [A]) to view and manage playlists."
        } else {
            "No playlists found. Press [N] to create one."
        };
        frame.render_widget(
            Paragraph::new(msg)
                .block(Block::default().padding(Padding::new(0, 0, 1, 0)))
                .style(Style::default().fg(t.text_muted)),
            area,
        );
        return ListHitbox::default();
    }

    let inner_w = area.width as usize;
    let items: Vec<ListItem> = app
        .playlists
        .iter()
        .map(|pl| {
            let owner = pl
                .user
                .as_ref()
                .map(|u| sanitize_terminal_text(&u.username, "Unknown"))
                .unwrap_or_else(|| "Unknown".to_string());
            let pl_title = sanitize_terminal_text(&pl.title, "Playlist");
            let priv_tag = if pl.sharing.as_deref() == Some("private") {
                "  Private"
            } else {
                ""
            };
            let meta = format!(
                "{:>3} tracks · {:>7}{}",
                pl.track_count,
                format_ms(pl.duration),
                if priv_tag.is_empty() {
                    "         "
                } else {
                    priv_tag
                }
            );
            let budget = inner_w.saturating_sub(3 + meta.chars().count());
            let (title_fit, owner_fit, pad) = fit_title_and_artist(&pl_title, &owner, budget);

            let mut spans = vec![Span::styled(title_fit, Style::default().fg(t.text))];
            if !owner_fit.is_empty() {
                spans.push(Span::styled(
                    format!(" — {owner_fit}"),
                    Style::default().fg(t.text_secondary),
                ));
            }
            if pad > 0 {
                spans.push(Span::raw(" ".repeat(pad)));
            }
            spans.push(Span::raw(" "));
            spans.push(Span::styled(
                format!("{:>3} tracks · {:>7}", pl.track_count, format_ms(pl.duration)),
                Style::default().fg(t.text_muted),
            ));
            if !priv_tag.is_empty() {
                spans.push(Span::styled(priv_tag, Style::default().fg(t.warning)));
            } else {
                spans.push(Span::raw("         "));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();

    render_selectable_list(
        frame,
        area,
        items,
        Block::default().style(Style::default().bg(t.bg)),
        app.playlists_sel,
        initial_offset,
        t,
    )
}

fn render_following(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    t: &ResolvedTheme,
    initial_offset: usize,
) -> ListHitbox {
    if let Some((_, ref tracks)) = app.opened_artist {
        return render_track_list(
            frame,
            area,
            tracks,
            app.artist_tracks_sel,
            initial_offset,
            app,
            t,
        );
    }

    if app.following.is_empty() {
        let msg = if app.me.is_none() {
            "Sign in (press [A]) to browse followed artists."
        } else {
            "Not following any artists yet."
        };
        frame.render_widget(
            Paragraph::new(msg)
                .block(Block::default().padding(Padding::new(0, 0, 1, 0)))
                .style(Style::default().fg(t.text_muted)),
            area,
        );
        return ListHitbox::default();
    }

    let inner_w = area.width as usize;
    let items: Vec<ListItem> = app
        .following
        .iter()
        .map(|u| {
            let uname = sanitize_terminal_text(&u.username, "Artist");
            let meta = format!(
                "{:>3} tracks · {:>6} followers",
                u.track_count,
                format_compact_count(u.followers_count),
            );
            let budget = inner_w.saturating_sub(3 + meta.chars().count());
            let name_fit = fit_text_width(&uname, budget);
            let pad = budget.saturating_sub(name_fit.chars().count());
            ListItem::new(Line::from(vec![
                Span::styled(name_fit, Style::default().fg(t.text)),
                Span::raw(" ".repeat(pad + 1)),
                Span::styled(meta, Style::default().fg(t.text_muted)),
            ]))
        })
        .collect();

    render_selectable_list(
        frame,
        area,
        items,
        Block::default().style(Style::default().bg(t.bg)),
        app.following_sel,
        initial_offset,
        t,
    )
}

fn render_search(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    t: &ResolvedTheme,
    initial_offset: usize,
) -> ListHitbox {
    let inner_w = area.width as usize;
    match app.search_scope {
        SearchScope::Tracks => {
            render_track_list(frame, area, &app.search_tracks, app.search_sel, initial_offset, app, t)
        }
        SearchScope::Playlists => {
            if app.search_playlists.is_empty() {
                frame.render_widget(
                    Paragraph::new("Press [/] to search playlists or paste a soundcloud.com URL.")
                        .block(Block::default().padding(Padding::new(0, 0, 1, 0)))
                        .style(Style::default().fg(t.text_muted)),
                    area,
                );
                return ListHitbox::default();
            }
            let items: Vec<ListItem> = app
                .search_playlists
                .iter()
                .map(|pl| {
                    let owner = pl
                        .user
                        .as_ref()
                        .map(|u| sanitize_terminal_text(&u.username, "Unknown"))
                        .unwrap_or_else(|| "Unknown".to_string());
                    let pl_title = sanitize_terminal_text(&pl.title, "Playlist");
                    let meta = format!("{:>3} tracks", pl.track_count);
                    let budget = inner_w.saturating_sub(3 + meta.chars().count());
                    let (title_fit, owner_fit, pad) =
                        fit_title_and_artist(&pl_title, &owner, budget);
                    let mut spans = vec![Span::styled(title_fit, Style::default().fg(t.text))];
                    if !owner_fit.is_empty() {
                        spans.push(Span::styled(
                            format!(" — {owner_fit}"),
                            Style::default().fg(t.text_secondary),
                        ));
                    }
                    if pad > 0 {
                        spans.push(Span::raw(" ".repeat(pad)));
                    }
                    spans.push(Span::raw(" "));
                    spans.push(Span::styled(meta, Style::default().fg(t.text_muted)));
                    ListItem::new(Line::from(spans))
                })
                .collect();
            render_selectable_list(
                frame,
                area,
                items,
                Block::default().style(Style::default().bg(t.bg)),
                app.search_sel,
                initial_offset,
                t,
            )
        }
        SearchScope::Users => {
            if app.search_users.is_empty() {
                frame.render_widget(
                    Paragraph::new("Press [/] to search users.")
                        .block(Block::default().padding(Padding::new(0, 0, 1, 0)))
                        .style(Style::default().fg(t.text_muted)),
                    area,
                );
                return ListHitbox::default();
            }
            let items: Vec<ListItem> = app
                .search_users
                .iter()
                .map(|u| {
                    let uname = sanitize_terminal_text(&u.username, "User");
                    let meta = format!("{:>6} followers", format_compact_count(u.followers_count));
                    let budget = inner_w.saturating_sub(3 + meta.chars().count());
                    let name_fit = fit_text_width(&uname, budget);
                    let pad = budget.saturating_sub(name_fit.chars().count());
                    ListItem::new(Line::from(vec![
                        Span::styled(name_fit, Style::default().fg(t.text)),
                        Span::raw(" ".repeat(pad + 1)),
                        Span::styled(meta, Style::default().fg(t.text_muted)),
                    ]))
                })
                .collect();
            render_selectable_list(
                frame,
                area,
                items,
                Block::default().style(Style::default().bg(t.bg)),
                app.search_sel,
                initial_offset,
                t,
            )
        }
    }
}

fn render_settings(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    t: &ResolvedTheme,
    initial_offset: usize,
) -> ListHitbox {
    let bridge_val = if app.config.drm_browser_bridge {
        Span::styled("On (Chromium CDP for DRM tracks)", Style::default().fg(t.warning))
    } else {
        Span::styled("Off (browser disabled)", Style::default().fg(t.positive))
    };

    let browser_val = match app.config.browser_path {
        Some(ref p) => p.clone(),
        None => match app.detected_browser {
            Some(ref d) => format!("Auto ({d})"),
            None => "Not found (Enter to set path)".to_string(),
        },
    };

    let account_val = match app.me {
        Some(ref u) => format!("@{} (signed in)", sanitize_terminal_text(&u.username, "user")),
        None if app.config.oauth_token.is_some() => "Token saved (verifying)".to_string(),
        None => "Signed out".to_string(),
    };

    let cid_val = app
        .config
        .client_id
        .as_deref()
        .map(|s| format!("{}...", &s[..s.len().min(10)]))
        .unwrap_or_else(|| "Pending".into());

    let theme_path_hint = app
        .paths
        .theme_file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "theme.json".into());

    let bool_span = |v: bool| {
        if v {
            Span::styled("On", Style::default().fg(t.positive))
        } else {
            Span::styled("Off", Style::default().fg(t.text_muted))
        }
    };

    let rows: Vec<(&str, Span)> = vec![
        ("DRM browser bridge", bridge_val),
        (
            "DRM fallback mode",
            Span::styled(app.config.drm_fallback_mode.label(), Style::default().fg(t.text)),
        ),
        (
            "Bridge launch mode",
            Span::styled(app.config.browser_bridge_mode.label(), Style::default().fg(t.text)),
        ),
        (
            "Close bridge on non-DRM",
            bool_span(app.config.auto_close_bridge_on_non_drm),
        ),
        (
            "Browser path",
            Span::styled(browser_val, Style::default().fg(t.text)),
        ),
        (
            "Stream quality",
            Span::styled(app.config.stream_quality.label(), Style::default().fg(t.text)),
        ),
        ("Autoplay related radio", bool_span(app.config.autoplay_related)),
        ("Waveform scrubber", bool_span(app.config.show_waveform)),
        ("Timed comments", bool_span(app.config.show_timed_comments)),
        ("Cover art", bool_span(app.config.show_cover_art)),
        ("Spectrum meter", bool_span(app.config.show_visualizer)),
        (
            "Theme preset",
            Span::styled(
                format!("{} (Enter to cycle)", app.theme_palette.name),
                Style::default().fg(t.accent),
            ),
        ),
        (
            "Reload theme JSON",
            Span::styled(theme_path_hint, Style::default().fg(t.text_secondary)),
        ),
        (
            "Browser login (CDP)",
            Span::styled(account_val, Style::default().fg(t.text)),
        ),
        (
            "Paste OAuth token",
            Span::styled("Enter token", Style::default().fg(t.text_secondary)),
        ),
        (
            "Refresh client_id",
            Span::styled(cid_val, Style::default().fg(t.text_muted)),
        ),
        (
            "Sign out",
            Span::styled("Clear session", Style::default().fg(t.negative)),
        ),
    ];

    let items: Vec<ListItem> = rows
        .into_iter()
        .map(|(label, val)| {
            ListItem::new(Line::from(vec![
                Span::styled(format!("{label:<28} "), Style::default().fg(t.text_secondary)),
                val,
            ]))
        })
        .collect();

    render_selectable_list(
        frame,
        area,
        items,
        Block::default().style(Style::default().bg(t.bg)),
        app.settings_sel,
        initial_offset,
        t,
    )
}

fn render_inspector(frame: &mut Frame, area: Rect, app: &AppState, t: &ResolvedTheme) {
    let shell = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(t.border))
        .padding(Padding::new(2, 1, 0, 0))
        .style(Style::default().bg(t.surface));
    let inner = shell.inner(area);
    frame.render_widget(shell, area);

    let head = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Title aligned with Sidebar/Main
            Constraint::Length(1), // Shared hairline rule
            Constraint::Min(4),    // Content
        ])
        .split(inner);

    let backend_tag = match app.active_backend {
        ActiveBackend::PureRust => "",
        ActiveBackend::Preview30s => "30s Preview",
        ActiveBackend::BrowserBridge => "Browser Bridge",
    };
    render_heading_bar(
        frame,
        head[0],
        Line::from(Span::styled(
            "Now Playing",
            Style::default().fg(t.text_secondary).add_modifier(Modifier::BOLD),
        )),
        backend_tag,
        t,
    );
    render_rule(frame, head[1], t.border, t.surface);

    let body = head[2];
    let Some(ref track) = app.current_track else {
        frame.render_widget(
            Paragraph::new("Select a track to listen.\n\n[i] Hide panel")
                .wrap(Wrap { trim: true })
                .block(Block::default().padding(Padding::new(0, 0, 1, 0)))
                .style(Style::default().fg(t.text_muted)),
            body,
        );
        return;
    };

    let has_art = app.config.show_cover_art && app.current_art.is_some();
    let art_h = if has_art { 9 } else { 5 };
    let wf_h = if app.config.show_waveform { 7 } else { 0 };
    let spec_h = if app.config.show_visualizer { 4 } else { 0 };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(art_h),
            Constraint::Length(wf_h),
            Constraint::Length(spec_h),
            Constraint::Min(4),
        ])
        .split(body);

    // 1. Cover Art + Track Identity
    let meta_cols = if has_art {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(18),
                Constraint::Length(2),
                Constraint::Min(10),
            ])
            .split(chunks[0])
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(0),
                Constraint::Length(0),
                Constraint::Min(10),
            ])
            .split(chunks[0])
    };

    if has_art
        && let Some(ref art) = app.current_art
        && meta_cols[0].width >= 8
    {
        render_halfblock_art(frame, meta_cols[0], art);
    }

    let track_title = sanitize_terminal_text(
        &track.title,
        if track.permalink.is_empty() {
            "untitled"
        } else {
            &track.permalink
        },
    );
    let track_artist = sanitize_terminal_text(track.artist_name(), "Artist");
    let genre_str = sanitize_terminal_text(track.genre.as_deref().unwrap_or(""), "");
    let stats = format!(
        "{} plays · {} likes · {} reposts",
        format_compact_count(track.playback_count.unwrap_or(0)),
        format_compact_count(track.likes_count.unwrap_or(0)),
        format_compact_count(track.reposts_count.unwrap_or(0)),
    );

    let mut meta_lines = vec![
        Line::from(Span::styled(
            track_title,
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(track_artist, Style::default().fg(t.accent))),
    ];
    if !genre_str.is_empty() {
        meta_lines.push(Line::from(Span::styled(
            genre_str,
            Style::default().fg(t.text_muted),
        )));
    }
    meta_lines.push(Line::from(""));
    meta_lines.push(Line::from(Span::styled(
        stats,
        Style::default().fg(t.text_muted),
    )));
    frame.render_widget(
        Paragraph::new(meta_lines).wrap(Wrap { trim: true }),
        meta_cols[2],
    );

    // 2. Waveform Scrubber Hero
    if app.config.show_waveform && chunks[1].height >= 5 {
        let wf_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1), // Spacer
                Constraint::Length(1), // Label + time
                Constraint::Min(3),    // Reflected waveform canvas
            ])
            .split(chunks[1]);

        let time_label = format!(
            "{} / {}",
            format_ms(app.position_ms),
            format_ms(app.duration_ms)
        );
        render_heading_bar(
            frame,
            wf_rows[1],
            Line::from(Span::styled("Waveform", Style::default().fg(t.text_secondary))),
            &time_label,
            t,
        );

        let progress = if app.duration_ms > 0 {
            (app.position_ms as f64 / app.duration_ms as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        if let Some((tid, ref wf)) = app.current_waveform
            && tid == track.id
            && !wf.samples.is_empty()
        {
            render_soundcloud_waveform(frame, wf_rows[2], &wf.samples, progress, t);
        } else {
            frame.render_widget(
                Paragraph::new("Loading waveform...")
                    .style(Style::default().fg(t.text_muted)),
                wf_rows[2],
            );
        }
    }

    // 3. Compact Mono-Accent Spectrum Strip
    if app.config.show_visualizer && chunks[2].height >= 3 {
        let sp_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(2),
            ])
            .split(chunks[2]);
        render_heading_bar(
            frame,
            sp_rows[0],
            Line::from(Span::styled("Spectrum", Style::default().fg(t.text_muted))),
            "[v]",
            t,
        );
        render_spectrum_strip(frame, sp_rows[1], &app.spectrum, t);
    }

    // 4. Timed Comments
    if app.config.show_timed_comments && chunks[3].height >= 3 {
        let cm_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(chunks[3]);
        render_heading_bar(
            frame,
            cm_rows[1],
            Line::from(Span::styled(
                "Timed Comments",
                Style::default().fg(t.text_secondary),
            )),
            "[c] Post",
            t,
        );
        render_rule(frame, cm_rows[2], t.border, t.surface);

        let comment_lines: Vec<Line> = if let Some((tid, ref list)) = app.current_comments
            && tid == track.id
        {
            if list.is_empty() {
                vec![Line::from(Span::styled(
                    "No timed comments yet.",
                    Style::default().fg(t.text_muted),
                ))]
            } else {
                list.iter()
                    .take(30)
                    .map(|c| {
                        let ts = c.timestamp.unwrap_or(0);
                        let near = ts.abs_diff(app.position_ms) < 5_000;
                        let user = c
                            .user
                            .as_ref()
                            .map(|u| sanitize_terminal_text(&u.username, "anon"))
                            .unwrap_or_else(|| "anon".to_string());
                        let body_text = sanitize_terminal_text(&c.body, "");
                        let ts_style = if near {
                            Style::default().fg(t.accent).add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(t.text_muted)
                        };
                        Line::from(vec![
                            Span::styled(format!("{}  ", format_ms(ts)), ts_style),
                            Span::styled(format!("{user}: "), Style::default().fg(t.text_secondary)),
                            Span::styled(body_text, Style::default().fg(t.text)),
                        ])
                    })
                    .collect()
            }
        } else {
            vec![Line::from(Span::styled(
                "Loading comments...",
                Style::default().fg(t.text_muted),
            ))]
        };
        frame.render_widget(
            Paragraph::new(comment_lines).wrap(Wrap { trim: true }),
            cm_rows[3],
        );
    }
}

/// Renders SoundCloud's reflected ember/stone waveform using only CP437 half/full block glyphs.
fn render_soundcloud_waveform(
    frame: &mut Frame,
    area: Rect,
    samples: &[i32],
    progress: f64,
    t: &ResolvedTheme,
) {
    let w = area.width as usize;
    let h = area.height as usize;
    if w == 0 || h == 0 || samples.is_empty() {
        return;
    }

    let max_val = samples.iter().copied().max().unwrap_or(1).max(1) as f64;
    let playhead_col = ((progress * (w.saturating_sub(1)) as f64).round() as usize)
        .min(w.saturating_sub(1));

    let upper_rows = h.div_ceil(2);
    let lower_rows = h - upper_rows;
    let upper_sub = (upper_rows * 2).max(1);
    let lower_sub = (lower_rows * 2).max(1);

    let cols_norm: Vec<f64> = (0..w)
        .map(|col| {
            let start = col * samples.len() / w;
            let end = ((col + 1) * samples.len() / w).max(start + 1).min(samples.len());
            let peak = samples[start..end].iter().copied().max().unwrap_or(0).max(0);
            (peak as f64 / max_val).clamp(0.0, 1.0)
        })
        .collect();

    let mut lines = Vec::with_capacity(h);
    for row in 0..h {
        let mut spans = Vec::with_capacity(w);
        for (col, &norm) in cols_norm.iter().enumerate() {
            if col == playhead_col && progress > 0.0 {
                spans.push(Span::styled("│", Style::default().fg(t.text)));
                continue;
            }
            let played = progress > 0.0 && col <= playhead_col;
            if row < upper_rows {
                let filled = ((norm * upper_sub as f64).round() as usize).max(1);
                let dist_from_seam = upper_rows - 1 - row;
                let low_half = dist_from_seam * 2;
                let glyph = if filled >= low_half + 2 {
                    "█"
                } else if filled > low_half {
                    "▄"
                } else {
                    " "
                };
                let color = if played { t.accent } else { t.waveform_unplayed };
                spans.push(Span::styled(glyph, Style::default().fg(color)));
            } else {
                let filled = (norm * 0.65 * lower_sub as f64).round() as usize;
                let dist_from_seam = row - upper_rows;
                let top_half = dist_from_seam * 2;
                let glyph = if filled >= top_half + 2 {
                    "█"
                } else if filled > top_half {
                    "▀"
                } else {
                    " "
                };
                let color = if played { t.accent_soft } else { t.border };
                spans.push(Span::styled(glyph, Style::default().fg(color)));
            }
        }
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_spectrum_strip(
    frame: &mut Frame,
    area: Rect,
    spectrum: &[f32; 24],
    t: &ResolvedTheme,
) {
    let w = area.width as usize;
    let h = area.height as usize;
    if w == 0 || h == 0 {
        return;
    }
    let total_sub = (h * 2).max(1);
    let mut lines = Vec::with_capacity(h);
    for row in 0..h {
        let mut spans = Vec::with_capacity(w);
        let dist_from_bottom = h - 1 - row;
        let base_sub = dist_from_bottom * 2;
        for col in 0..w {
            let idx = (col * spectrum.len() / w).min(spectrum.len() - 1);
            let mag = spectrum[idx].clamp(0.0, 1.0);
            let filled = (mag * total_sub as f32).round() as usize;
            let glyph = if filled >= base_sub + 2 {
                "█"
            } else if filled > base_sub {
                "▄"
            } else {
                " "
            };
            let color = if mag > 0.72 { t.accent } else { t.accent_soft };
            spans.push(Span::styled(glyph, Style::default().fg(color)));
        }
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_halfblock_art(frame: &mut Frame, area: Rect, art: &crate::app::DecodedArt) {
    let rows = area.height.min(9) as u32;
    let cols = area.width.min(18) as u32;
    if rows == 0 || cols == 0 || art.width == 0 || art.height == 0 {
        return;
    }

    let mut lines = Vec::with_capacity(rows as usize);
    for y_cell in 0..rows {
        let mut spans = Vec::with_capacity(cols as usize);
        let py_top = ((y_cell * 2) * art.height / (rows * 2)).min(art.height - 1);
        let py_bot = ((y_cell * 2 + 1) * art.height / (rows * 2)).min(art.height - 1);
        for x_cell in 0..cols {
            let px = (x_cell * art.width / cols).min(art.width - 1);
            let idx_top = ((py_top * art.width + px) * 3) as usize;
            let idx_bot = ((py_bot * art.width + px) * 3) as usize;
            let fg = Color::Rgb(art.rgb[idx_top], art.rgb[idx_top + 1], art.rgb[idx_top + 2]);
            let bg = Color::Rgb(art.rgb[idx_bot], art.rgb[idx_bot + 1], art.rgb[idx_bot + 2]);
            spans.push(Span::styled("▀", Style::default().fg(fg).bg(bg)));
        }
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_player_bar(frame: &mut Frame, area: Rect, app: &AppState, t: &ResolvedTheme) {
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(t.border))
        .padding(Padding::new(2, 2, 0, 0))
        .style(Style::default().bg(t.surface));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(inner);

    let (status_icon, icon_color) = match app.playback_status {
        PlaybackStatus::Playing => ("▶", t.accent),
        PlaybackStatus::Paused => ("||", t.warning),
        PlaybackStatus::Buffering => ("..", t.text_muted),
        PlaybackStatus::Stopped => ("■", t.text_muted),
    };

    let (title, artist) = match app.current_track {
        Some(ref tr) => (
            sanitize_terminal_text(&tr.title, "untitled"),
            sanitize_terminal_text(tr.artist_name(), "Artist"),
        ),
        None => ("Nothing queued".to_string(), "Select a track to play".to_string()),
    };

    let vol_str = if app.muted {
        "Muted".to_string()
    } else {
        format!("Vol {}%", app.config.volume)
    };
    let mut flag_spans = Vec::new();
    match app.active_backend {
        ActiveBackend::PureRust => {}
        ActiveBackend::Preview30s => {
            flag_spans.push(Span::styled("30s Preview   ", Style::default().fg(t.text_muted)));
        }
        ActiveBackend::BrowserBridge => {
            flag_spans.push(Span::styled("Bridge   ", Style::default().fg(t.warning)));
        }
    }
    flag_spans.push(Span::styled(
        format!("{vol_str}   "),
        Style::default().fg(if app.muted { t.warning } else { t.text_secondary }),
    ));
    flag_spans.push(Span::styled(
        if app.config.shuffle { "Shuf On   " } else { "Shuf Off   " },
        Style::default().fg(if app.config.shuffle { t.accent } else { t.text_muted }),
    ));
    flag_spans.push(Span::styled(
        format!("Rep {}", app.config.repeat_mode.label()),
        Style::default().fg(if matches!(app.config.repeat_mode, crate::config::RepeatMode::Off) {
            t.text_muted
        } else {
            t.accent
        }),
    ));
    let right_line = Line::from(flag_spans);
    let right_w = right_line.width() as u16;

    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Min(16),
            Constraint::Length(right_w.min(inner.width / 2)),
        ])
        .split(rows[0]);

    let left_budget = top_cols[0].width as usize;
    let prefix_w = status_icon.chars().count() + 2;
    let (title_fit, artist_fit, _) =
        fit_title_and_artist(&title, &artist, left_budget.saturating_sub(prefix_w));
    let mut left_spans = vec![
        Span::styled(
            format!("{status_icon}  "),
            Style::default().fg(icon_color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            title_fit,
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        ),
    ];
    if !artist_fit.is_empty() {
        left_spans.push(Span::styled(
            format!(" — {artist_fit}"),
            Style::default().fg(t.text_secondary),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(left_spans)), top_cols[0]);
    frame.render_widget(
        Paragraph::new(right_line).alignment(Alignment::Right),
        top_cols[1],
    );

    // Hardware scrub bar + crisp time readout
    let time_str = format!(
        "  {} / {}",
        format_ms(app.position_ms),
        format_ms(app.duration_ms)
    );
    let time_w = time_str.chars().count();
    let bar_w = (rows[1].width as usize).saturating_sub(time_w);
    let ratio = if app.duration_ms > 0 {
        (app.position_ms as f64 / app.duration_ms as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let mut bar_spans = Vec::new();
    if bar_w > 2 {
        let filled = ((ratio * (bar_w - 1) as f64).round() as usize).min(bar_w - 1);
        let rem = (bar_w - 1).saturating_sub(filled);
        if filled > 0 {
            bar_spans.push(Span::styled("─".repeat(filled), Style::default().fg(t.accent)));
        }
        bar_spans.push(Span::styled(
            "│",
            Style::default().fg(if app.duration_ms > 0 { t.text } else { t.text_muted }),
        ));
        if rem > 0 {
            bar_spans.push(Span::styled("─".repeat(rem), Style::default().fg(t.border_focus)));
        }
    }
    bar_spans.push(Span::styled(time_str, Style::default().fg(t.text_secondary)));
    frame.render_widget(Paragraph::new(Line::from(bar_spans)), rows[1]);
}

fn render_modal(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    modal: &ModalState,
    t: &ResolvedTheme,
    prev: &UiLayout,
    layout: &mut UiLayout,
) {
    let popup = centered_rect(72, 65, area);
    frame.render_widget(Clear, popup);

    match modal {
        ModalState::Help => {
            let lines = vec![
                Line::from(Span::styled(
                    "Keyboard & Mouse Controls",
                    Style::default().fg(t.text).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from("  1..9        Jump to library section (9 = Settings)"),
                Line::from("  Tab / h,l   Switch focus (Sidebar / Main) or Search scope"),
                Line::from("  ↑↓ / j,k    Move selection (or scroll wheel)"),
                Line::from("  Click/Ent   Play track, open playlist/artist, toggle setting"),
                Line::from("  Esc/RClick  Go back or close dialog"),
                Line::from("  Space       Play / Pause"),
                Line::from("  , / . (<>)  Previous / Next track"),
                Line::from("  ← / →       Seek -5s / +5s    ([ / ] = -30s / +30s)"),
                Line::from("  + / - / m   Volume up / down / mute"),
                Line::from("  l / r       Like / Repost track"),
                Line::from("  a / N       Add track to playlist / Create playlist"),
                Line::from("  c           Post timed comment at playhead"),
                Line::from("  q           Append track to queue"),
                Line::from("  /           Search SoundCloud or resolve URL"),
                Line::from("  o           Open track in browser"),
                Line::from("  i / v       Toggle Now Playing panel / Spectrum"),
                Line::from("  s / R       Toggle Shuffle / Cycle Repeat"),
                Line::from("  A           Sign in / paste oauth_token"),
                Line::from("  M           Load next page"),
                Line::from("  Q           Quit"),
            ];
            let styled: Vec<Line> = lines
                .into_iter()
                .map(|l| l.style(Style::default().fg(t.text_secondary)))
                .collect();
            let p = Paragraph::new(styled)
                .block(
                    Block::default()
                        .title(" Help  [Esc] Close ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(t.border_focus))
                        .padding(Padding::new(2, 2, 1, 1))
                        .style(Style::default().bg(t.surface)),
                )
                .wrap(Wrap { trim: false });
            frame.render_widget(p, popup);
        }
        ModalState::TextInput {
            title,
            hint,
            buffer,
            ..
        } => {
            let box_rect = centered_rect(70, 28, area);
            frame.render_widget(Clear, box_rect);
            let lines = vec![
                Line::from(Span::styled(hint.as_str(), Style::default().fg(t.text_muted))),
                Line::from(""),
                Line::from(vec![
                    Span::styled("▎ ", Style::default().fg(t.accent)),
                    Span::styled(
                        buffer.as_str(),
                        Style::default().fg(t.text).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("_", Style::default().fg(t.accent)),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "[Enter] Submit   [Esc] Cancel",
                    Style::default().fg(t.text_secondary),
                )),
            ];
            frame.render_widget(
                Paragraph::new(lines)
                    .block(
                        Block::default()
                            .title(format!(" {title} "))
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(t.border_focus))
                            .padding(Padding::new(2, 2, 1, 1))
                            .style(Style::default().bg(t.surface)),
                    )
                    .wrap(Wrap { trim: true }),
                box_rect,
            );
        }
        ModalState::PlaylistPicker { track, selected } => {
            let items: Vec<ListItem> = app
                .playlists
                .iter()
                .map(|pl| {
                    let pl_title = sanitize_terminal_text(&pl.title, "Playlist");
                    ListItem::new(Line::from(vec![
                        Span::styled(pl_title, Style::default().fg(t.text)),
                        Span::styled(
                            format!("  ({} tracks)", pl.track_count),
                            Style::default().fg(t.text_muted),
                        ),
                    ]))
                })
                .collect();
            let tr_title = sanitize_terminal_text(&track.title, "Track");
            let title =
                format!(" Add \"{tr_title}\" to Playlist  [Click/Enter] Add  [N] New  [Esc] Cancel ");
            let block = Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(t.border_focus))
                .padding(Padding::new(1, 1, 1, 1))
                .style(Style::default().bg(t.surface));
            layout.picker_inner =
                render_selectable_list(frame, popup, items, block, *selected, prev.picker_inner.offset, t);
        }
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}

fn fit_text_width(text: &str, max_cols: usize) -> String {
    let len = text.chars().count();
    if len <= max_cols {
        return text.to_string();
    }
    if max_cols == 0 {
        return String::new();
    }
    if max_cols <= 3 {
        return text.chars().take(max_cols).collect();
    }
    let mut s: String = text.chars().take(max_cols - 3).collect();
    s.push_str("...");
    s
}

/// Balances track/playlist title and artist/owner inside `budget` columns, returning `(title, artist, right_pad)`.
fn fit_title_and_artist(title: &str, artist: &str, budget: usize) -> (String, String, usize) {
    if budget == 0 {
        return (String::new(), String::new(), 0);
    }
    let t_len = title.chars().count();
    let a_len = artist.chars().count();
    let sep = 3; // " — "

    if t_len + sep + a_len <= budget {
        let used = t_len + sep + a_len;
        return (
            title.to_string(),
            artist.to_string(),
            budget.saturating_sub(used),
        );
    }

    if budget <= 14 {
        let t_fit = fit_text_width(title, budget);
        let pad = budget.saturating_sub(t_fit.chars().count());
        return (t_fit, String::new(), pad);
    }

    let artist_max = (budget / 3).max(8).min(a_len + 1);
    let title_budget = budget.saturating_sub(sep + artist_max);
    let t_fit = fit_text_width(title, title_budget);
    let rem_for_artist = budget.saturating_sub(t_fit.chars().count() + sep);
    let a_fit = fit_text_width(artist, rem_for_artist);
    let used = t_fit.chars().count() + sep + a_fit.chars().count();
    (t_fit, a_fit, budget.saturating_sub(used))
}

pub fn format_compact_count(n: u64) -> String {
    let trim_zero = |val: f64, suffix: &str| {
        let s = format!("{val:.1}");
        if let Some(whole) = s.strip_suffix(".0") {
            format!("{whole}{suffix}")
        } else {
            format!("{s}{suffix}")
        }
    };
    if n >= 1_000_000 {
        trim_zero(n as f64 / 1_000_000.0, "M")
    } else if n >= 1_000 {
        trim_zero(n as f64 / 1_000.0, "K")
    } else {
        n.to_string()
    }
}

/// Normalize stylized/emoji-heavy SoundCloud titles and usernames into clean, single-width glyphs
/// supported by standard Windows Console (`conhost.exe`) and terminal fonts, eliminating `[?]`
/// replacement boxes and cursor-column drift.
pub fn sanitize_terminal_text(input: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = false;

    for ch in input.chars() {
        if let Some(mapped) = map_safe_char(ch) {
            if mapped == ' ' {
                if !prev_space && !out.is_empty() {
                    out.push(' ');
                    prev_space = true;
                }
            } else {
                out.push(mapped);
                prev_space = false;
            }
        }
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn map_safe_char(ch: char) -> Option<char> {
    let cp = ch as u32;

    // Strip invisible/control/variation-selector/zero-width characters.
    if cp <= 0x001F
        || (0x007F..=0x009F).contains(&cp)
        || (0x200B..=0x200F).contains(&cp)
        || (0x202A..=0x202E).contains(&cp)
        || (0x2060..=0x206F).contains(&cp)
        || (0xFE00..=0xFE0F).contains(&cp)
        || cp == 0x20E3
        || cp == 0xFEFF
        || (0xE0000..=0xE007F).contains(&cp)
    {
        return None;
    }

    // Standard ASCII, Latin-1/Extended, Greek, and Cyrillic (all supported cleanly).
    if (0x0020..=0x024F).contains(&cp)
        || (0x0370..=0x03FF).contains(&cp)
        || (0x0400..=0x04FF).contains(&cp)
    {
        return Some(ch);
    }

    // Fullwidth ASCII -> standard ASCII
    if (0xFF01..=0xFF5E).contains(&cp) {
        return char::from_u32(cp - 0xFEE0);
    }
    if cp == 0x3000 {
        return Some(' ');
    }

    // Mathematical Alphanumeric Symbols (Bold, Italic, Script, Fraktur, Double-Struck, Sans, Mono)
    if (0x1D400..=0x1D6A3).contains(&cp) {
        let offset = (cp - 0x1D400) % 52;
        return Some(if offset < 26 {
            (b'A' + offset as u8) as char
        } else {
            (b'a' + (offset - 26) as u8) as char
        });
    }
    if (0x1D7CE..=0x1D7FF).contains(&cp) {
        let offset = (cp - 0x1D7CE) % 10;
        return Some((b'0' + offset as u8) as char);
    }

    // Enclosed Alphanumerics (Ⓐ-ⓩ, 🄰-🅉, 🅐-🅩, 🅰-🆉)
    if (0x24B6..=0x24CF).contains(&cp) {
        return Some((b'A' + (cp - 0x24B6) as u8) as char);
    }
    if (0x24D0..=0x24E9).contains(&cp) {
        return Some((b'a' + (cp - 0x24D0) as u8) as char);
    }
    for base in [0x1F130u32, 0x1F150, 0x1F170] {
        if (base..=base + 25).contains(&cp) {
            return Some((b'A' + (cp - base) as u8) as char);
        }
    }

    // Letterlike Symbols holes left by Mathematical Alphanumerics + safe punctuation/symbols
    match ch {
        'ℎ' => Some('h'),
        'ℬ' => Some('B'),
        'ℂ' => Some('C'),
        'ℰ' => Some('E'),
        'ℱ' => Some('F'),
        'ℋ' | 'ℍ' => Some('H'),
        'ℐ' | 'ℑ' => Some('I'),
        'ℒ' => Some('L'),
        'ℳ' => Some('M'),
        'ℕ' => Some('N'),
        'ℙ' => Some('P'),
        'ℚ' => Some('Q'),
        'ℛ' | 'ℜ' | 'ℝ' => Some('R'),
        'ℤ' => Some('Z'),
        'ℯ' => Some('e'),
        'ℊ' => Some('g'),
        'ℴ' => Some('o'),
        '☆' | '★' | '✦' | '✧' | '✩' | '✪' | '✫' | '✬' | '✭' | '✮' | '✯' | '✰' | '✿'
        | '❀' => Some('*'),
        '【' | '『' | '「' | '《' | '〈' => Some('['),
        '】' | '』' | '」' | '》' | '〉' => Some(']'),
        '♥' | '❤' => Some('♥'),
        '♪' | '♫' | '♬' => Some('♫'),
        '‐' | '‑' | '‒' | '–' | '—' | '―' => Some(ch),
        '‘' | '’' | '‚' => Some('\''),
        '“' | '”' | '„' => Some('"'),
        '†' | '•' | '·' | '…' | '€' | '←' | '↑' | '→' | '↓' => Some(ch),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_emojis_math_fonts_fullwidth_and_preserves_cyrillic() {
        assert_eq!(
            sanitize_terminal_text("star67- jersey_krush.wav😓🫁💊", "fallback"),
            "star67- jersey_krush.wav"
        );
        assert_eq!(
            sanitize_terminal_text("𝑱𝒂𝒎𝒆𝒔 ꩜𝒂𝒔𝒊𝒔ᬊᬁ꧂", "fallback"),
            "James asis"
        );
        assert_eq!(sanitize_terminal_text("Ｚａｖｅｎ", "fallback"), "Zaven");
        assert_eq!(sanitize_terminal_text("☆iwsadb☆", "fallback"), "*iwsadb*");
        assert_eq!(
            sanitize_terminal_text("рукаблуд санина 💦🍑", "fallback"),
            "рукаблуд санина"
        );
        assert_eq!(
            sanitize_terminal_text("🔥🔥", "untitled-track"),
            "untitled-track"
        );
    }

    #[test]
    fn formats_compact_counts_and_balances_tabular_columns() {
        assert_eq!(format_compact_count(885_603), "885.6K");
        assert_eq!(format_compact_count(12_000), "12K");
        assert_eq!(format_compact_count(1_500_000), "1.5M");
        assert_eq!(format_compact_count(136), "136");

        let (t_fit, a_fit, pad) = fit_title_and_artist(
            "A Very Long Track Title That Exceeds Column Budget",
            "Artist Name",
            28,
        );
        assert_eq!(t_fit.chars().count() + 3 + a_fit.chars().count() + pad, 28);
    }
}
