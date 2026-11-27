use std::io::Cursor;

use anyhow::{Context, Result, anyhow};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::formats::probe::Hint;

use crate::audio::ts_demux::extract_audio_if_ts;

#[derive(Debug, Clone)]
pub struct DecodedPcm {
    pub sample_rate: u32,
    pub channels: usize,
    pub samples: Vec<f32>,
}

/// Decode a single HLS segment (or full progressive audio buffer) into interleaved `f32` PCM.
/// When `init_bytes` is provided (from `#EXT-X-MAP`), it is prepended for fMP4 decoding.
pub fn decode_audio_bytes(
    init_bytes: Option<&[u8]>,
    segment_bytes: &[u8],
    ext_hint: Option<&str>,
) -> Result<DecodedPcm> {
    let mut combined;
    let payload: &[u8] = if let Some(init) = init_bytes {
        combined = Vec::with_capacity(init.len() + segment_bytes.len());
        combined.extend_from_slice(init);
        combined.extend_from_slice(segment_bytes);
        &combined
    } else if let Some(es) = extract_audio_if_ts(segment_bytes) {
        combined = es;
        &combined
    } else {
        segment_bytes
    };

    let owned = payload.to_vec();
    let cursor = Cursor::new(owned);
    let mss = MediaSourceStream::new(Box::new(cursor), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = ext_hint {
        hint.with_extension(ext);
    } else if init_bytes.is_some() || starts_with_mp4_box(payload) {
        hint.with_extension("mp4");
    } else if looks_like_adts(payload) {
        hint.with_extension("aac");
    }

    let mut reader = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .context("symphonia failed probing audio container")?;

    let track = reader
        .first_track_known_codec(TrackType::Audio)
        .ok_or_else(|| anyhow!("no decodable audio track found in media chunk"))?
        .clone();

    let audio_params = track
        .codec_params
        .as_ref()
        .and_then(|cp| cp.audio())
        .ok_or_else(|| anyhow!("missing audio codec parameters"))?
        .clone();

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
        .context("failed creating symphonia audio decoder")?;

    let track_id = track.id;
    let mut out_samples = Vec::new();
    let mut sample_rate = audio_params.sample_rate.unwrap_or(44_100);
    let mut channels = audio_params
        .channels
        .as_ref()
        .map(|c| c.count())
        .unwrap_or(2)
        .max(1);

    loop {
        let packet = match reader.next_packet() {
            Ok(Some(pkt)) => pkt,
            Ok(None) => break,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => return Err(err).context("symphonia packet read failed"),
        };

        if packet.track_id != track_id {
            continue;
        }

        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = decoded.spec();
                sample_rate = spec.rate();
                channels = spec.channels().count().max(1);
                let mut frame_buf = Vec::with_capacity(decoded.samples_interleaved());
                decoded.copy_to_vec_interleaved::<f32>(&mut frame_buf);
                out_samples.extend_from_slice(&frame_buf);
            }
            Err(SymphoniaError::DecodeError(_)) => {
                // Skip isolated corrupt frame and keep decoding.
                continue;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
            }
            Err(err) => return Err(err).context("symphonia decode failed"),
        }
    }

    Ok(DecodedPcm {
        sample_rate,
        channels,
        samples: out_samples,
    })
}

fn starts_with_mp4_box(data: &[u8]) -> bool {
    data.len() >= 8 && matches!(&data[4..8], b"ftyp" | b"styp" | b"moof" | b"moov")
}

fn looks_like_adts(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] == 0xFF && (data[1] & 0xF6) == 0xF0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_minimal_wav_bytes() {
        // 16-bit mono PCM WAV (8 samples at 44100 Hz)
        let mut wav = Vec::new();
        let num_samples: u32 = 8;
        let data_bytes = num_samples * 2;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&(44100u32 * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..num_samples {
            let s = ((i as i16) * 1000).to_le_bytes();
            wav.extend_from_slice(&s);
        }

        let pcm = decode_audio_bytes(None, &wav, Some("wav")).unwrap();
        assert_eq!(pcm.sample_rate, 44100);
        assert_eq!(pcm.channels, 1);
        assert_eq!(pcm.samples.len(), 8);
    }
}
