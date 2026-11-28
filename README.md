# sc-cli

Lightweight pure-Rust SoundCloud Terminal UI client using SoundCloud's web `api-v2`, native HLS + Symphonia + CPAL playback, and an optional toggleable Chromium CDP bridge for DRM-protected tracks.

## Features
- **Pure-Rust Streaming (`symphonia` + `cpal` + `rubato`):** Streams `.m3u8` HLS (fMP4 with `#EXT-X-MAP`, ADTS AAC, MP3, and MPEG-TS via built-in TS PES demuxer) and progressive audio into an in-memory ring buffer with low RAM usage.
- **Web App API (`api-v2.soundcloud.com`):**
  - Dynamic `client_id` extraction and auto-refresh from SoundCloud web JS bundles.
  - Logged-in session (`oauth_token`) support for Stream feed, Likes, Playlists (full batch track hydration + create/add/remove), Following, Play History, Search (Tracks / Playlists / Users), URL resolution (`/resolve`), and Waveforms.
- **Toggleable DRM Browser Bridge (`9 Settings`):**
  - **OFF by default (Max Performance):** Zero browser processes ever launch; DRM-locked tracks fall back to 30s preview, opening in your default browser, or skipping (configurable).
  - **ON:** Launches a minimal Chromium CDP worker (auto-detecting Chrome, Edge, Helium, Brave) only when a DRM-only track is played, and can auto-close it when returning to non-DRM tracks.
- **TUI (`ratatui` + `crossterm`):** Sidebar navigation, mouse click & scroll-wheel control, JSON theme presets (`theme.json`), reflected SoundCloud waveform scrubber, live spectrum meter, half-block cover art, Discord Rich Presence (`Listening` status with artwork & progress), shuffled queue & autoplay related tracks.

## Quick Start
```powershell
cargo run --release
# or run the built binary directly:
.\target\release\sc-cli.exe
```

## Signing In
1. Go to **9 Settings -> Sign In via Browser (CDP)** to log into SoundCloud and capture your `oauth_token` cookie automatically, **or**
2. Press **`A`** anywhere and paste your `oauth_token` cookie from DevTools (`Application -> Cookies -> soundcloud.com -> oauth_token`).

## Keybindings
- `1..9` — Jump to section (`9` = Settings)
- `Tab` / `Shift+Tab` — Switch focus (or cycle Search scope / Discover mode)
- `↑` `↓` / `j` `k` / Scroll Wheel — Move selection (also click sidebar sections)
- `Enter` — Play track / Open playlist or artist / Toggle setting
- `Esc` / `Backspace` — Back out of opened playlist/artist or close modal
- `Space` — Play / Pause
- `,` / `.` (or `<` / `>`) — Previous / Next track
- `←` / `→` (`[` / `]`) — Seek ±5s (±30s)
- `+` / `-` / `m` — Volume up / down / mute
- `l` — Like / unlike track
- `a` / `N` / `d` — Add to playlist / New playlist / Remove track from playlist or queue
- `/` — Search or paste any `https://soundcloud.com/...` URL
- `o` — Open track in default browser
- `i` / `v` — Toggle Inspector / Spectrum visualizer
- `s` / `R` — Toggle Shuffle / Cycle Repeat
- `M` — Load next page
- `?` — Help overlay, `Q` — Quit
