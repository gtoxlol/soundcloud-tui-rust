use anyhow::{Context, Result, anyhow};
use m3u8_rs::{MasterPlaylist, MediaPlaylist, Playlist};
use reqwest::{Client, Url};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum HlsError {
    #[error("stream uses encrypted DRM ({0})")]
    EncryptedDrm(String),
    #[error("failed parsing HLS manifest: {0}")]
    InvalidManifest(String),
}

#[derive(Debug, Clone)]
pub struct HlsSegment {
    pub url: String,
    pub duration_secs: f64,
    pub start_secs: f64,
    pub init_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HlsPlaylistPlan {
    pub segments: Vec<HlsSegment>,
    pub total_duration_secs: f64,
}

impl HlsPlaylistPlan {
    /// Locate the segment index covering `target_secs`.
    pub fn segment_for_time(&self, target_secs: f64) -> Option<(usize, f64)> {
        if self.segments.is_empty() {
            return None;
        }
        let clamped = target_secs.clamp(0.0, self.total_duration_secs.max(0.0));
        let idx = self
            .segments
            .partition_point(|seg| seg.start_secs + seg.duration_secs <= clamped)
            .min(self.segments.len() - 1);
        let offset_in_seg = (clamped - self.segments[idx].start_secs).max(0.0);
        Some((idx, offset_in_seg))
    }
}

/// Fetch and parse an `.m3u8` URL (automatically resolving one master-playlist hop if needed).
pub async fn fetch_hls_plan(http: &Client, manifest_url: &str) -> Result<HlsPlaylistPlan> {
    let (body, base) = fetch_text(http, manifest_url).await?;
    match parse_hls_bytes(body.as_bytes(), &base)? {
        ParsedPlaylist::Media(plan) => Ok(plan),
        ParsedPlaylist::Master(variant_url) => {
            let (sub_body, sub_base) = fetch_text(http, &variant_url).await?;
            match parse_hls_bytes(sub_body.as_bytes(), &sub_base)? {
                ParsedPlaylist::Media(plan) => Ok(plan),
                ParsedPlaylist::Master(_) => Err(anyhow!("nested master playlists are unsupported")),
            }
        }
    }
}

async fn fetch_text(http: &Client, url: &str) -> Result<(String, Url)> {
    let base = Url::parse(url).with_context(|| format!("invalid URL: {url}"))?;
    let resp = http
        .get(url)
        .send()
        .await
        .with_context(|| format!("failed fetching HLS manifest {url}"))?
        .error_for_status()
        .with_context(|| format!("HLS manifest returned error for {url}"))?;
    let final_url = resp.url().clone();
    let text = resp.text().await?;
    Ok((text, if final_url.as_str().is_empty() { base } else { final_url }))
}

#[derive(Debug)]
enum ParsedPlaylist {
    Master(String),
    Media(HlsPlaylistPlan),
}

fn parse_hls_bytes(bytes: &[u8], base_url: &Url) -> Result<ParsedPlaylist> {
    match m3u8_rs::parse_playlist_res(bytes) {
        Ok(Playlist::MasterPlaylist(master)) => {
            let variant_url = pick_master_variant(&master, base_url)?;
            Ok(ParsedPlaylist::Master(variant_url))
        }
        Ok(Playlist::MediaPlaylist(media)) => {
            let plan = build_media_plan(&media, base_url)?;
            Ok(ParsedPlaylist::Media(plan))
        }
        Err(err) => Err(HlsError::InvalidManifest(format!("{err:?}")).into()),
    }
}

fn pick_master_variant(master: &MasterPlaylist, base_url: &Url) -> Result<String> {
    if let Some(best) = master
        .variants
        .iter()
        .filter(|v| !v.is_i_frame && !v.uri.is_empty())
        .max_by_key(|v| v.bandwidth)
    {
        return resolve_uri(base_url, &best.uri);
    }
    if let Some(alt) = master
        .alternatives
        .iter()
        .find_map(|a| a.uri.as_deref().filter(|u| !u.is_empty()))
    {
        return resolve_uri(base_url, alt);
    }
    Err(anyhow!("master HLS playlist contained no playable variants"))
}

fn build_media_plan(media: &MediaPlaylist, base_url: &Url) -> Result<HlsPlaylistPlan> {
    let mut segments = Vec::with_capacity(media.segments.len());
    let mut cursor_secs = 0.0f64;
    let mut current_init: Option<String> = None;

    for seg in &media.segments {
        if let Some(ref key) = seg.key {
            let method_upper = format!("{:?}", key.method).to_uppercase();
            if method_upper != "NONE" && !method_upper.contains("NONE") {
                return Err(HlsError::EncryptedDrm(method_upper).into());
            }
        }
        if let Some(ref map) = seg.map {
            current_init = Some(resolve_uri(base_url, &map.uri)?);
        }
        let duration_secs = (seg.duration as f64).max(0.0);
        let url = resolve_uri(base_url, &seg.uri)?;
        segments.push(HlsSegment {
            url,
            duration_secs,
            start_secs: cursor_secs,
            init_url: current_init.clone(),
        });
        cursor_secs += duration_secs;
    }

    if segments.is_empty() {
        return Err(anyhow!("media HLS playlist contained zero segments"));
    }

    Ok(HlsPlaylistPlan {
        segments,
        total_duration_secs: cursor_secs,
    })
}

fn resolve_uri(base: &Url, uri: &str) -> Result<String> {
    if uri.starts_with("http://") || uri.starts_with("https://") {
        return Ok(uri.to_string());
    }
    Ok(base
        .join(uri)
        .with_context(|| format!("failed resolving relative URI `{uri}` against `{base}`"))?
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fmp4_hls_playlist_with_ext_x_map_and_seeks() {
        let m3u8 = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:10
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:9.5,
seg0.m4s
#EXTINF:10.0,
seg1.m4s
#EXTINF:5.5,
seg2.m4s
#EXT-X-ENDLIST
";
        let base = Url::parse("https://cf-hls-media.sndcdn.com/playlist/track/pl.m3u8").unwrap();
        let ParsedPlaylist::Media(plan) = parse_hls_bytes(m3u8.as_bytes(), &base).unwrap() else {
            panic!("expected media playlist");
        };
        assert_eq!(plan.segments.len(), 3);
        assert_eq!(
            plan.segments[0].init_url.as_deref(),
            Some("https://cf-hls-media.sndcdn.com/playlist/track/init.mp4")
        );
        assert_eq!(
            plan.segments[1].url,
            "https://cf-hls-media.sndcdn.com/playlist/track/seg1.m4s"
        );
        assert!((plan.total_duration_secs - 25.0).abs() < 1e-6);

        let (idx, off) = plan.segment_for_time(12.0).unwrap();
        assert_eq!(idx, 1);
        assert!((off - 2.5).abs() < 1e-6);
    }

    #[test]
    fn rejects_drm_key_method() {
        let m3u8 = "\
#EXTM3U
#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://key\"
#EXTINF:10.0,
seg0.m4s
#EXT-X-ENDLIST
";
        let base = Url::parse("https://cdn.example/pl.m3u8").unwrap();
        let err = parse_hls_bytes(m3u8.as_bytes(), &base).unwrap_err();
        assert!(err.to_string().contains("DRM"));
    }
}
