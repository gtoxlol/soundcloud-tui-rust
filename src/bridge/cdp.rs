use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::bridge::browser::{detect_chromium_browser, pick_free_port};
use crate::config::BrowserBridgeMode;

#[derive(Debug)]
pub enum BridgeCommand {
    Configure {
        browser_path: Option<String>,
        mode: BrowserBridgeMode,
        profile_dir: PathBuf,
    },
    PlayTrack {
        track_id: u64,
        permalink_url: String,
        volume: u8,
    },
    Pause,
    Resume,
    SeekMs(u64),
    SetVolume(u8),
    StopAndShutdown,
}

#[derive(Debug, Clone)]
pub enum BridgeEvent {
    Active(bool),
    Buffering,
    Playing,
    Paused,
    Progress {
        track_id: u64,
        position_ms: u64,
        duration_ms: u64,
    },
    TrackEnded(u64),
    Error(String),
}

#[derive(Clone)]
pub struct BridgeEngineHandle {
    tx: mpsc::UnboundedSender<BridgeCommand>,
}

impl BridgeEngineHandle {
    pub fn spawn(
        http: Client,
        browser_path: Option<String>,
        mode: BrowserBridgeMode,
        profile_dir: PathBuf,
        events: mpsc::UnboundedSender<BridgeEvent>,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(run_bridge_worker(
            http,
            browser_path,
            mode,
            profile_dir,
            rx,
            events,
        ));
        Self { tx }
    }

    pub fn send(&self, cmd: BridgeCommand) {
        let _ = self.tx.send(cmd);
    }
}

#[derive(Debug, Deserialize)]
struct TargetInfo {
    #[serde(rename = "type")]
    target_type: String,
    #[serde(rename = "webSocketDebuggerUrl")]
    ws_url: Option<String>,
}

struct CdpSession {
    child: Child,
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

impl CdpSession {
    async fn spawn(
        http: &Client,
        browser_exe: &Path,
        profile_dir: &Path,
        headless: bool,
        initial_url: &str,
    ) -> Result<Self> {
        std::fs::create_dir_all(profile_dir)
            .with_context(|| format!("failed creating CDP profile {}", profile_dir.display()))?;
        let port = pick_free_port()?;

        let mut cmd = Command::new(browser_exe);
        cmd.arg(format!("--remote-debugging-port={port}"))
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--autoplay-policy=no-user-gesture-required")
            .arg("--disable-background-timer-throttling")
            .arg("--disable-renderer-backgrounding")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        if headless {
            cmd.arg("--headless=new");
        } else {
            cmd.arg("--window-size=480,360")
                .arg("--window-position=-2400,-2400");
        }
        cmd.arg(initial_url);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed launching browser at {}", browser_exe.display()))?;

        let list_url = format!("http://127.0.0.1:{port}/json/list");
        let mut ws_url = None;
        for _ in 0..40 {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(anyhow!(
                    "browser exited immediately with status {status} (check if another instance holds the profile)"
                ));
            }
            if let Ok(resp) = http.get(&list_url).send().await
                && let Ok(targets) = resp.json::<Vec<TargetInfo>>().await
                && let Some(found) = targets
                    .into_iter()
                    .find(|t| t.target_type == "page" && t.ws_url.is_some())
            {
                ws_url = found.ws_url;
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }

        let ws_url = ws_url.ok_or_else(|| {
            let _ = child.start_kill();
            anyhow!("timed out waiting for browser CDP endpoint on port {port}")
        })?;

        let (ws, _) = connect_async(&ws_url)
            .await
            .context("failed connecting WebSocket to browser CDP")?;

        let mut sess = Self {
            child,
            ws,
            next_id: 1,
        };
        let _ = sess.call("Page.enable", json!({})).await;
        let _ = sess.call("Network.enable", json!({})).await;
        Ok(sess)
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        self.ws
            .send(Message::Text(payload.to_string().into()))
            .await
            .context("CDP WebSocket send failed")?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
        while tokio::time::Instant::now() < deadline {
            let msg = tokio::time::timeout(Duration::from_secs(5), self.ws.next()).await;
            let Some(Ok(frame)) = msg.ok().flatten() else {
                return Err(anyhow!("CDP connection closed while waiting for {method}"));
            };
            if let Message::Text(txt) = frame
                && let Ok(val) = serde_json::from_str::<Value>(&txt)
                && val.get("id").and_then(|v| v.as_u64()) == Some(id)
            {
                if let Some(err) = val.get("error") {
                    return Err(anyhow!("CDP `{method}` error: {err}"));
                }
                return Ok(val.get("result").cloned().unwrap_or(Value::Null));
            }
        }
        Err(anyhow!("CDP `{method}` timed out"))
    }

    async fn eval_json(&mut self, expr: &str) -> Result<Value> {
        let res = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expr,
                    "returnByValue": true,
                    "awaitPromise": false,
                }),
            )
            .await?;
        Ok(res
            .pointer("/result/value")
            .cloned()
            .unwrap_or(Value::Null))
    }

    async fn shutdown(mut self) {
        let _ = self.ws.close(None).await;
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

/// Open a visible browser login window to `soundcloud.com/signin`, wait for the `oauth_token` cookie,
/// capture it via CDP, and close the login window.
pub async fn capture_oauth_token_via_browser(
    http: Client,
    browser_path: Option<String>,
    profile_dir: PathBuf,
) -> Result<String> {
    let exe = detect_chromium_browser(browser_path.as_deref())
        .ok_or_else(|| anyhow!("no Chromium browser found; set browser_path in Settings"))?;

    std::fs::create_dir_all(&profile_dir)?;
    let port = pick_free_port()?;
    let mut child = Command::new(&exe)
        .arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--window-size=920,760")
        .arg("https://soundcloud.com/signin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed launching login browser {}", exe.display()))?;

    let list_url = format!("http://127.0.0.1:{port}/json/list");
    let mut ws_url = None;
    for _ in 0..40 {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(anyhow!("login browser closed before connecting ({status})"));
        }
        if let Ok(resp) = http.get(&list_url).send().await
            && let Ok(targets) = resp.json::<Vec<TargetInfo>>().await
            && let Some(found) = targets
                .into_iter()
                .find(|t| t.target_type == "page" && t.ws_url.is_some())
        {
            ws_url = found.ws_url;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let ws_url = ws_url.ok_or_else(|| {
        let _ = child.start_kill();
        anyhow!("timed out connecting to login browser CDP")
    })?;

    let (ws, _) = connect_async(&ws_url).await?;
    let mut sess = CdpSession {
        child,
        ws,
        next_id: 1,
    };
    let _ = sess.call("Network.enable", json!({})).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(_)) = sess.child.try_wait() {
            return Err(anyhow!("login browser window was closed before sign-in finished"));
        }
        if let Ok(cookies) = sess.call("Network.getAllCookies", json!({})).await
            && let Some(arr) = cookies.get("cookies").and_then(|c| c.as_array())
        {
            for c in arr {
                let name = c.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let domain = c.get("domain").and_then(|v| v.as_str()).unwrap_or("");
                let value = c.get("value").and_then(|v| v.as_str()).unwrap_or("");
                if name == "oauth_token"
                    && domain.contains("soundcloud.com")
                    && !value.is_empty()
                {
                    sess.shutdown().await;
                    return Ok(value.to_string());
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(750)).await;
    }

    sess.shutdown().await;
    Err(anyhow!("timed out waiting for SoundCloud sign-in cookie"))
}

async fn run_bridge_worker(
    http: Client,
    mut browser_path: Option<String>,
    mut mode: BrowserBridgeMode,
    mut profile_dir: PathBuf,
    mut rx: mpsc::UnboundedReceiver<BridgeCommand>,
    events: mpsc::UnboundedSender<BridgeEvent>,
) {
    let mut session: Option<CdpSession> = None;
    let mut active_track_id: Option<u64> = None;
    let mut ended_reported = false;
    let mut poll = tokio::time::interval(Duration::from_millis(350));

    loop {
        tokio::select! {
            maybe_cmd = rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    if let Some(s) = session.take() {
                        s.shutdown().await;
                    }
                    break;
                };

                match cmd {
                    BridgeCommand::Configure { browser_path: bp, mode: m, profile_dir: pd } => {
                        browser_path = bp;
                        mode = m;
                        profile_dir = pd;
                    }
                    BridgeCommand::PlayTrack { track_id, permalink_url, volume } => {
                        active_track_id = Some(track_id);
                        ended_reported = false;
                        let _ = events.send(BridgeEvent::Buffering);

                        if session.is_none() {
                            let Some(exe) = detect_chromium_browser(browser_path.as_deref()) else {
                                let _ = events.send(BridgeEvent::Error(
                                    "DRM Browser Bridge enabled, but no Chromium browser was found".into(),
                                ));
                                continue;
                            };
                            let headless = matches!(mode, BrowserBridgeMode::Headless);
                            match CdpSession::spawn(&http, &exe, &profile_dir, headless, &permalink_url).await {
                                Ok(mut s) => {
                                    let _ = s.call(
                                        "Network.setBlockedURLs",
                                        json!({"urls": ["*.png", "*.jpg", "*.jpeg", "*.webp", "*.gif", "*.woff", "*.woff2"]}),
                                    ).await;
                                    session = Some(s);
                                    let _ = events.send(BridgeEvent::Active(true));
                                }
                                Err(err) => {
                                    let _ = events.send(BridgeEvent::Error(format!(
                                        "Failed launching DRM browser bridge: {err:#}"
                                    )));
                                    continue;
                                }
                            }
                        } else if let Some(ref mut s) = session {
                            let _ = s.call("Page.navigate", json!({"url": permalink_url})).await;
                        }

                        // Wait briefly for SoundCloud SPA player to mount, trigger play & apply volume.
                        if let Some(ref mut s) = session {
                            let vol_f = (volume as f64) / 100.0;
                            for _ in 0..16 {
                                tokio::time::sleep(Duration::from_millis(300)).await;
                                if let Ok(v) = s.eval_json(&js_ensure_playing(vol_f)).await
                                    && v.as_bool() == Some(true)
                                {
                                    let _ = events.send(BridgeEvent::Playing);
                                    break;
                                }
                            }
                        }
                    }
                    BridgeCommand::Pause => {
                        if let Some(ref mut s) = session {
                            let _ = s.eval_json(JS_PAUSE).await;
                            let _ = events.send(BridgeEvent::Paused);
                        }
                    }
                    BridgeCommand::Resume => {
                        if let Some(ref mut s) = session {
                            let _ = s.eval_json(JS_PLAY).await;
                            let _ = events.send(BridgeEvent::Playing);
                        }
                    }
                    BridgeCommand::SeekMs(ms) => {
                        if let Some(ref mut s) = session {
                            let secs = (ms as f64) / 1000.0;
                            let _ = s.eval_json(&js_seek_secs(secs)).await;
                        }
                    }
                    BridgeCommand::SetVolume(vol) => {
                        if let Some(ref mut s) = session {
                            let vol_f = (vol as f64) / 100.0;
                            let _ = s.eval_json(&js_set_volume(vol_f)).await;
                        }
                    }
                    BridgeCommand::StopAndShutdown => {
                        active_track_id = None;
                        if let Some(s) = session.take() {
                            s.shutdown().await;
                        }
                        let _ = events.send(BridgeEvent::Active(false));
                    }
                }
            }
            _ = poll.tick() => {
                if let (Some(tid), Some(s)) = (active_track_id, session.as_mut()) {
                    match s.eval_json(JS_STATUS).await {
                        Ok(val) if val.is_object() => {
                            let pos_ms = val.get("posMs").and_then(|v| v.as_u64()).unwrap_or(0);
                            let dur_ms = val.get("durMs").and_then(|v| v.as_u64()).unwrap_or(0);
                            let ended = val.get("ended").and_then(|v| v.as_bool()).unwrap_or(false);
                            let _ = events.send(BridgeEvent::Progress {
                                track_id: tid,
                                position_ms: pos_ms,
                                duration_ms: dur_ms,
                            });
                            if ended && !ended_reported {
                                ended_reported = true;
                                let _ = events.send(BridgeEvent::TrackEnded(tid));
                            }
                        }
                        Ok(_) => {}
                        Err(_) => {
                            if let Some(dead) = session.take() {
                                dead.shutdown().await;
                            }
                            active_track_id = None;
                            let _ = events.send(BridgeEvent::Active(false));
                        }
                    }
                }
            }
        }
    }
}

fn js_ensure_playing(vol: f64) -> String {
    format!(
        r#"(() => {{
            const media = [...document.querySelectorAll('audio,video')];
            for (const m of media) {{ m.volume = {vol:.3}; m.muted = false; }}
            const btn = document.querySelector('.listenEngagement__playback .playControl, .l-listen-hero .sc-button-play, button.sc-button-play');
            if (btn) {{
                const playing = btn.classList.contains('sc-button-pause') || btn.getAttribute('title') === 'Pause';
                if (!playing) btn.click();
                return true;
            }}
            if (media.length > 0) {{
                media[0].play().catch(() => {{}});
                return true;
            }}
            return false;
        }})()"#
    )
}

const JS_PLAY: &str = r#"(() => {
    const btn = document.querySelector('.playControl, button.sc-button-play');
    if (btn && !btn.classList.contains('sc-button-pause') && !btn.classList.contains('playing')) btn.click();
    for (const m of document.querySelectorAll('audio,video')) { if (m.paused) m.play().catch(()=>{}); }
})()"#;

const JS_PAUSE: &str = r#"(() => {
    const btn = document.querySelector('.playControl.playing, button.sc-button-pause');
    if (btn) btn.click();
    for (const m of document.querySelectorAll('audio,video')) { if (!m.paused) m.pause(); }
})()"#;

fn js_set_volume(vol: f64) -> String {
    format!(
        r#"(() => {{
            for (const m of document.querySelectorAll('audio,video')) {{ m.volume = {vol:.3}; m.muted = false; }}
        }})()"#
    )
}

fn js_seek_secs(secs: f64) -> String {
    format!(
        r#"(() => {{
            for (const m of document.querySelectorAll('audio,video')) {{
                if (isFinite(m.duration) && m.duration > 0) m.currentTime = Math.min({secs:.3}, m.duration);
            }}
        }})()"#
    )
}

const JS_STATUS: &str = r#"(() => {
    const parseClock = (s) => {
        if (!s) return 0;
        const parts = s.trim().split(':').map(Number);
        if (parts.some(isNaN)) return 0;
        return parts.reduce((acc, v) => acc * 60 + v, 0) * 1000;
    };
    const m = [...document.querySelectorAll('audio,video')].find(x => isFinite(x.duration) && x.duration > 0);
    if (m) {
        return {
            posMs: Math.round(m.currentTime * 1000),
            durMs: Math.round(m.duration * 1000),
            ended: Boolean(m.ended || (m.duration > 1 && m.currentTime >= m.duration - 0.35 && m.paused))
        };
    }
    const passed = document.querySelector('.playbackTimeline__timePassed span[aria-hidden="true"]')?.textContent;
    const dur = document.querySelector('.playbackTimeline__duration span[aria-hidden="true"]')?.textContent;
    const posMs = parseClock(passed);
    const durMs = parseClock(dur);
    return { posMs, durMs, ended: durMs > 1000 && posMs >= durMs - 400 };
})()"#;
