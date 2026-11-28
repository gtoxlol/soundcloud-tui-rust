use std::io;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

pub const DISCORD_APP_ID: &str = "1576128450266407155";

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const MAX_FRAME_BYTES: usize = 1_048_576;
const RECONNECT_COOLDOWN: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordPresence {
    pub track_id: u64,
    pub title: String,
    pub artist: String,
    pub artwork_url: Option<String>,
    pub permalink_url: Option<String>,
    pub duration_ms: u64,
    pub position_ms: u64,
    pub is_playing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscordCommand {
    Update(DiscordPresence),
    Clear,
    Shutdown,
}

/// Non-blocking handle driving local Discord Desktop Rich Presence over IPC.
#[derive(Clone)]
pub struct DiscordRpcHandle {
    tx: mpsc::UnboundedSender<DiscordCommand>,
}

impl DiscordRpcHandle {
    pub fn spawn(app_id: String) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(run_discord_worker(app_id, rx));
        Self { tx }
    }

    #[cfg(test)]
    pub fn noop() -> Self {
        let (tx, _rx) = mpsc::unbounded_channel();
        Self { tx }
    }

    #[cfg(test)]
    pub fn for_test() -> (Self, mpsc::UnboundedReceiver<DiscordCommand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx }, rx)
    }

    pub fn send(&self, cmd: DiscordCommand) {
        let _ = self.tx.send(cmd);
    }
}

#[cfg(windows)]
type IpcStream = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(unix)]
type IpcStream = tokio::net::UnixStream;

async fn run_discord_worker(app_id: String, mut rx: mpsc::UnboundedReceiver<DiscordCommand>) {
    let pid = std::process::id();
    let mut nonce: u64 = 1;
    let mut desired: Option<DiscordPresence> = None;
    let mut conn: Option<IpcStream> = None;
    let mut last_connect_try: Option<Instant> = None;

    loop {
        if conn.is_none() && desired.is_some() {
            let can_try = last_connect_try
                .map(|t| t.elapsed() >= RECONNECT_COOLDOWN)
                .unwrap_or(true);
            if can_try {
                last_connect_try = Some(Instant::now());
                if let Some(mut stream) = connect_ipc(&app_id).await {
                    let payload = build_set_activity_payload(
                        pid,
                        next_nonce(&mut nonce),
                        desired.as_ref(),
                        now_epoch_secs(),
                    );
                    if write_ipc_frame(&mut stream, OP_FRAME, &payload)
                        .await
                        .is_ok()
                    {
                        conn = Some(stream);
                    }
                }
            }
        }

        if let Some(ref mut stream) = conn {
            tokio::select! {
                maybe_cmd = rx.recv() => {
                    match coalesce_command(maybe_cmd, &mut rx) {
                        WorkerAction::SetDesired(next_desired) => {
                            desired = next_desired;
                            let payload = build_set_activity_payload(
                                pid,
                                next_nonce(&mut nonce),
                                desired.as_ref(),
                                now_epoch_secs(),
                            );
                            if write_ipc_frame(stream, OP_FRAME, &payload).await.is_err() {
                                conn = None;
                            }
                        }
                        WorkerAction::Shutdown => {
                            let clear = build_set_activity_payload(pid, next_nonce(&mut nonce), None, now_epoch_secs());
                            let _ = write_ipc_frame(stream, OP_FRAME, &clear).await;
                            let _ = write_ipc_frame(stream, OP_CLOSE, &json!({})).await;
                            break;
                        }
                    }
                }
                read_res = read_ipc_frame(stream) => {
                    match read_res {
                        Ok((OP_CLOSE, _)) | Err(_) => {
                            conn = None;
                        }
                        Ok(_) => {}
                    }
                }
            }
        } else if desired.is_some() {
            let retry_at = last_connect_try.unwrap_or_else(Instant::now) + RECONNECT_COOLDOWN;
            tokio::select! {
                maybe_cmd = rx.recv() => {
                    match coalesce_command(maybe_cmd, &mut rx) {
                        WorkerAction::SetDesired(next_desired) => {
                            let was_none = desired.is_none();
                            desired = next_desired;
                            if was_none && desired.is_some() {
                                last_connect_try = None;
                            }
                        }
                        WorkerAction::Shutdown => break,
                    }
                }
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(retry_at)) => {}
            }
        } else {
            match coalesce_command(rx.recv().await, &mut rx) {
                WorkerAction::SetDesired(next_desired) => {
                    desired = next_desired;
                    if desired.is_some() {
                        last_connect_try = None;
                    }
                }
                WorkerAction::Shutdown => break,
            }
        }
    }
}

enum WorkerAction {
    SetDesired(Option<DiscordPresence>),
    Shutdown,
}

fn coalesce_command(
    first: Option<DiscordCommand>,
    rx: &mut mpsc::UnboundedReceiver<DiscordCommand>,
) -> WorkerAction {
    let Some(mut latest) = first else {
        return WorkerAction::Shutdown;
    };
    while let Ok(next) = rx.try_recv() {
        latest = next;
        if matches!(latest, DiscordCommand::Shutdown) {
            return WorkerAction::Shutdown;
        }
    }
    match latest {
        DiscordCommand::Update(p) => WorkerAction::SetDesired(Some(p)),
        DiscordCommand::Clear => WorkerAction::SetDesired(None),
        DiscordCommand::Shutdown => WorkerAction::Shutdown,
    }
}

fn next_nonce(nonce: &mut u64) -> u64 {
    let val = *nonce;
    *nonce = nonce.wrapping_add(1);
    val
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(windows)]
async fn connect_ipc(app_id: &str) -> Option<IpcStream> {
    use tokio::net::windows::named_pipe::ClientOptions;

    for slot in 0..=9 {
        let pipe = format!(r"\\.\pipe\discord-ipc-{slot}");
        if let Ok(mut stream) = ClientOptions::new().open(&pipe)
            && perform_handshake(&mut stream, app_id).await.is_ok()
        {
            return Some(stream);
        }
    }
    None
}

#[cfg(unix)]
async fn connect_ipc(app_id: &str) -> Option<IpcStream> {
    let mut dirs = Vec::new();
    for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Ok(v) = std::env::var(var)
            && !v.is_empty()
        {
            dirs.push(std::path::PathBuf::from(v));
        }
    }
    dirs.push(std::path::PathBuf::from("/tmp"));

    for dir in dirs {
        for slot in 0..=9 {
            let path = dir.join(format!("discord-ipc-{slot}"));
            if let Ok(mut stream) = tokio::net::UnixStream::connect(&path).await
                && perform_handshake(&mut stream, app_id).await.is_ok()
            {
                return Some(stream);
            }
        }
    }
    None
}

async fn perform_handshake<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    app_id: &str,
) -> io::Result<()> {
    let hello = json!({
        "v": 1,
        "client_id": app_id,
    });
    write_ipc_frame(stream, OP_HANDSHAKE, &hello).await?;
    let (op, _) = tokio::time::timeout(Duration::from_secs(2), read_ipc_frame(stream))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "discord handshake timed out"))??;
    if op == OP_CLOSE {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "discord closed connection during handshake",
        ));
    }
    Ok(())
}

pub fn encode_ipc_frame(opcode: u32, payload: &Value) -> io::Result<Vec<u8>> {
    let body = serde_json::to_vec(payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let len = u32::try_from(body.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame too large"))?;
    let mut buf = Vec::with_capacity(8 + body.len());
    buf.extend_from_slice(&opcode.to_le_bytes());
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(&body);
    Ok(buf)
}

pub async fn write_ipc_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    opcode: u32,
    payload: &Value,
) -> io::Result<()> {
    let frame = encode_ipc_frame(opcode, payload)?;
    writer.write_all(&frame).await?;
    writer.flush().await
}

pub async fn read_ipc_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<(u32, Value)> {
    let mut header = [0u8; 8];
    reader.read_exact(&mut header).await?;
    let opcode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "discord IPC frame exceeds max size",
        ));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    let val = serde_json::from_slice(&body)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok((opcode, val))
}

/// Builds a `SET_ACTIVITY` RPC command payload (activity type `2` = Listening).
pub fn build_set_activity_payload(
    pid: u32,
    nonce: u64,
    presence: Option<&DiscordPresence>,
    now_secs: u64,
) -> Value {
    let Some(p) = presence else {
        return json!({
            "cmd": "SET_ACTIVITY",
            "args": { "pid": pid },
            "nonce": nonce.to_string(),
        });
    };

    let details = fit_discord_text(&p.title, "SoundCloud Track", 128);
    let raw_state = if p.is_playing {
        format!("by {}", p.artist)
    } else {
        format!("by {} (Paused)", p.artist)
    };
    let state = fit_discord_text(&raw_state, "Unknown Artist", 128);

    let mut activity = serde_json::Map::new();
    activity.insert("type".into(), json!(2));
    activity.insert("details".into(), json!(details));
    activity.insert("state".into(), json!(state));

    if p.is_playing {
        let pos_secs = p.position_ms / 1000;
        let start = now_secs.saturating_sub(pos_secs);
        let mut ts = serde_json::Map::new();
        ts.insert("start".into(), json!(start));
        if p.duration_ms > 0 {
            ts.insert("end".into(), json!(start + (p.duration_ms / 1000).max(1)));
        }
        activity.insert("timestamps".into(), Value::Object(ts));
    }

    if let Some(ref art) = p.artwork_url
        && is_http_url(art)
    {
        activity.insert(
            "assets".into(),
            json!({
                "large_image": art,
            }),
        );
    }

    if let Some(ref url) = p.permalink_url
        && is_http_url(url)
    {
        activity.insert(
            "buttons".into(),
            json!([
                {
                    "label": "Listen on SoundCloud",
                    "url": url,
                }
            ]),
        );
    }

    json!({
        "cmd": "SET_ACTIVITY",
        "args": {
            "pid": pid,
            "activity": Value::Object(activity),
        },
        "nonce": nonce.to_string(),
    })
}

fn is_http_url(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

/// Clamps strings cleanly to Discord's `[2, max_chars]` field bounds.
fn fit_discord_text(input: &str, fallback: &str, max_chars: usize) -> String {
    let trimmed = input.trim();
    let mut s = if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    };
    if s.chars().count() > max_chars {
        let keep = max_chars.saturating_sub(3);
        let mut cut: String = s.chars().take(keep).collect();
        cut.push_str("...");
        s = cut;
    }
    while s.chars().count() < 2 {
        s.push(' ');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_listening_activity_and_clear_payloads() {
        let p = DiscordPresence {
            track_id: 1,
            title: "X".into(),
            artist: "Secret Alex G".into(),
            artwork_url: Some("https://i1.sndcdn.com/artworks-abc-t500x500.jpg".into()),
            permalink_url: Some("https://soundcloud.com/artist/track".into()),
            duration_ms: 155_000,
            position_ms: 15_000,
            is_playing: true,
        };

        let payload = build_set_activity_payload(999, 7, Some(&p), 1_700_000_015);
        assert_eq!(payload["cmd"], "SET_ACTIVITY");
        assert_eq!(payload["args"]["pid"], 999);
        assert_eq!(payload["nonce"], "7");

        let act = &payload["args"]["activity"];
        assert_eq!(act["type"], 2);
        assert_eq!(act["details"], "X ");
        assert_eq!(act["state"], "by Secret Alex G");
        assert_eq!(act["timestamps"]["start"], 1_700_000_000);
        assert_eq!(act["timestamps"]["end"], 1_700_000_155);
        assert_eq!(
            act["assets"]["large_image"],
            "https://i1.sndcdn.com/artworks-abc-t500x500.jpg"
        );
        assert!(act["assets"]["large_text"].is_null());
        assert_eq!(
            act["buttons"][0]["url"],
            "https://soundcloud.com/artist/track"
        );

        let paused = DiscordPresence {
            is_playing: false,
            ..p
        };
        let paused_payload = build_set_activity_payload(999, 8, Some(&paused), 1_700_000_020);
        assert!(paused_payload["args"]["activity"]["timestamps"].is_null());
        assert_eq!(
            paused_payload["args"]["activity"]["state"],
            "by Secret Alex G (Paused)"
        );

        let clear = build_set_activity_payload(999, 9, None, 1_700_000_020);
        assert!(clear["args"]["activity"].is_null());
    }

    #[tokio::test]
    async fn performs_handshake_and_frame_exchange_over_duplex_stream() {
        let (mut client, mut server) = tokio::io::duplex(4096);

        let server_task = tokio::spawn(async move {
            let (op, hello) = read_ipc_frame(&mut server).await.unwrap();
            assert_eq!(op, OP_HANDSHAKE);
            assert_eq!(hello["client_id"], DISCORD_APP_ID);

            write_ipc_frame(&mut server, OP_FRAME, &json!({"cmd": "DISPATCH", "evt": "READY"}))
                .await
                .unwrap();

            let (op2, frame) = read_ipc_frame(&mut server).await.unwrap();
            assert_eq!(op2, OP_FRAME);
            assert_eq!(frame["args"]["activity"]["details"], "Nintendo 64");
        });

        perform_handshake(&mut client, DISCORD_APP_ID).await.unwrap();
        let activity = build_set_activity_payload(
            42,
            1,
            Some(&DiscordPresence {
                track_id: 77,
                title: "Nintendo 64".into(),
                artist: "Alex G".into(),
                artwork_url: None,
                permalink_url: None,
                duration_ms: 155_000,
                position_ms: 0,
                is_playing: true,
            }),
            1_700_000_000,
        );
        write_ipc_frame(&mut client, OP_FRAME, &activity)
            .await
            .unwrap();
        server_task.await.unwrap();
    }
}
