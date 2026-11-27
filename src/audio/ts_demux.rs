use std::collections::HashMap;

const TS_PACKET_SIZE: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;

/// Check whether a buffer begins with 188-byte MPEG-TS packets.
pub fn looks_like_mpeg_ts(data: &[u8]) -> bool {
    if data.len() < TS_PACKET_SIZE || data[0] != TS_SYNC_BYTE {
        return false;
    }
    if data.len() >= TS_PACKET_SIZE * 2 {
        data[TS_PACKET_SIZE] == TS_SYNC_BYTE
    } else {
        true
    }
}

/// If `data` is an MPEG-TS container, extract the raw elementary audio stream (ADTS AAC / MPEG audio).
/// Otherwise returns `None` so callers can pass `data` directly to Symphonia.
pub fn extract_audio_if_ts(data: &[u8]) -> Option<Vec<u8>> {
    if !looks_like_mpeg_ts(data) {
        return None;
    }
    let extracted = extract_ts_audio(data);
    if extracted.is_empty() {
        None
    } else {
        Some(extracted)
    }
}

/// Demux PAT/PMT and extract PES audio elementary payload from 188-byte MPEG-TS packets.
pub fn extract_ts_audio(data: &[u8]) -> Vec<u8> {
    let mut pmt_pid: Option<u16> = None;
    let mut audio_pid: Option<u16> = None;
    let mut pes_buffers: HashMap<u16, Vec<u8>> = HashMap::new();
    let mut out = Vec::new();

    for pkt in data.as_chunks::<TS_PACKET_SIZE>().0 {
        if pkt[0] != TS_SYNC_BYTE {
            continue;
        }
        let pusi = (pkt[1] & 0x40) != 0;
        let pid = (((pkt[1] & 0x1F) as u16) << 8) | (pkt[2] as u16);
        let afc = (pkt[3] >> 4) & 0x03;

        // Adaptation field control: 0b01 = payload only, 0b11 = adaptation + payload.
        if afc == 0 || afc == 2 {
            continue;
        }
        let mut offset = 4usize;
        if afc == 3 {
            if offset >= TS_PACKET_SIZE {
                continue;
            }
            let af_len = pkt[offset] as usize;
            offset += 1 + af_len;
        }
        if offset >= TS_PACKET_SIZE {
            continue;
        }
        let payload = &pkt[offset..];

        if pid == 0x0000 {
            if let Some(found_pmt) = parse_pat(payload, pusi) {
                pmt_pid = Some(found_pmt);
            }
            continue;
        }

        if Some(pid) == pmt_pid {
            if let Some(found_audio) = parse_pmt(payload, pusi) {
                audio_pid = Some(found_audio);
            }
            continue;
        }

        // Only collect packets belonging to the discovered audio PID (or heuristic fallback if PMT appeared later).
        let is_target = Some(pid) == audio_pid || (audio_pid.is_none() && pid >= 0x0020 && pid != 0x1FFF);
        if !is_target {
            continue;
        }

        let buf = pes_buffers.entry(pid).or_default();
        if pusi && !buf.is_empty() {
            if let Some(es) = strip_pes_header(buf)
                && (Some(pid) == audio_pid || looks_like_audio_es(es))
            {
                out.extend_from_slice(es);
            }
            buf.clear();
        }
        if pusi || !buf.is_empty() {
            buf.extend_from_slice(payload);
        }
    }

    // Flush trailing PES buffer.
    if let Some(apid) = audio_pid {
        if let Some(buf) = pes_buffers.remove(&apid)
            && let Some(es) = strip_pes_header(&buf)
        {
            out.extend_from_slice(es);
        }
    } else {
        for (_, buf) in pes_buffers {
            if let Some(es) = strip_pes_header(&buf)
                && looks_like_audio_es(es)
            {
                out.extend_from_slice(es);
            }
        }
    }

    out
}

fn parse_pat(payload: &[u8], pusi: bool) -> Option<u16> {
    let section = psi_section(payload, pusi)?;
    if section.len() < 12 || section[0] != 0x00 {
        return None;
    }
    let section_len = (((section[1] & 0x0F) as usize) << 8) | (section[2] as usize);
    let end = (3 + section_len).min(section.len()).saturating_sub(4);
    let mut pos = 8;
    while pos + 4 <= end {
        let prog_num = ((section[pos] as u16) << 8) | (section[pos + 1] as u16);
        let pid = (((section[pos + 2] & 0x1F) as u16) << 8) | (section[pos + 3] as u16);
        if prog_num != 0 {
            return Some(pid);
        }
        pos += 4;
    }
    None
}

fn parse_pmt(payload: &[u8], pusi: bool) -> Option<u16> {
    let section = psi_section(payload, pusi)?;
    if section.len() < 16 || section[0] != 0x02 {
        return None;
    }
    let section_len = (((section[1] & 0x0F) as usize) << 8) | (section[2] as usize);
    let end = (3 + section_len).min(section.len()).saturating_sub(4);
    let prog_info_len = (((section[10] & 0x0F) as usize) << 8) | (section[11] as usize);
    let mut pos = 12 + prog_info_len;
    while pos + 5 <= end {
        let stream_type = section[pos];
        let elem_pid = (((section[pos + 1] & 0x1F) as u16) << 8) | (section[pos + 2] as u16);
        let es_info_len = (((section[pos + 3] & 0x0F) as usize) << 8) | (section[pos + 4] as usize);
        // 0x03/0x04 = MPEG Audio (MP1/MP2/MP3), 0x0F = ADTS AAC, 0x11 = LATM AAC.
        if matches!(stream_type, 0x03 | 0x04 | 0x0F | 0x11) {
            return Some(elem_pid);
        }
        pos += 5 + es_info_len;
    }
    None
}

fn psi_section(payload: &[u8], pusi: bool) -> Option<&[u8]> {
    if !pusi || payload.is_empty() {
        return None;
    }
    let pointer = payload[0] as usize;
    let start = 1 + pointer;
    if start >= payload.len() {
        None
    } else {
        Some(&payload[start..])
    }
}

fn strip_pes_header(pes: &[u8]) -> Option<&[u8]> {
    if pes.len() < 9 || pes[0] != 0x00 || pes[1] != 0x00 || pes[2] != 0x01 {
        return None;
    }
    let stream_id = pes[3];
    // Audio streams are 0xC0..=0xDF.
    if !(0xC0..=0xDF).contains(&stream_id) {
        return None;
    }
    let header_data_len = pes[8] as usize;
    let payload_start = 9 + header_data_len;
    if payload_start >= pes.len() {
        None
    } else {
        Some(&pes[payload_start..])
    }
}

fn looks_like_audio_es(es: &[u8]) -> bool {
    es.len() >= 2 && es[0] == 0xFF && (es[1] & 0xE0) == 0xE0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_ts_packet(pid: u16, pusi: bool, payload: &[u8]) -> [u8; TS_PACKET_SIZE] {
        let mut pkt = [0xFFu8; TS_PACKET_SIZE];
        pkt[0] = TS_SYNC_BYTE;
        pkt[1] = (if pusi { 0x40 } else { 0 }) | ((pid >> 8) as u8 & 0x1F);
        pkt[2] = (pid & 0xFF) as u8;
        pkt[3] = 0x10; // payload only
        let copy_len = payload.len().min(TS_PACKET_SIZE - 4);
        pkt[4..4 + copy_len].copy_from_slice(&payload[..copy_len]);
        pkt
    }

    #[test]
    fn extracts_adts_aac_from_mpeg_ts() {
        // PAT pointing program 1 -> PMT PID 0x100
        let pat = [
            0x00, // pointer
            0x00, 0xB0, 0x0D, // table_id=0, section_len=13
            0x00, 0x01, 0xC1, 0x00, 0x00, // transport_stream_id, ver, sec
            0x00, 0x01, 0xE1, 0x00, // prog=1, PMT PID=0x0100
            0x00, 0x00, 0x00, 0x00, // CRC placeholder
        ];
        // PMT pointing stream_type 0x0F (ADTS AAC) -> PID 0x0101
        let pmt = [
            0x00, // pointer
            0x02, 0xB0, 0x12, // table_id=2, section_len=18
            0x00, 0x01, 0xC1, 0x00, 0x00, // program_number=1
            0xE1, 0x01, 0xF0, 0x00, // PCR_PID, prog_info_len=0
            0x0F, 0xE1, 0x01, 0xF0, 0x00, // AAC ADTS on PID 0x0101
            0x00, 0x00, 0x00, 0x00,
        ];
        let mut pes = vec![
            0x00, 0x00, 0x01, 0xC0, // PES start + audio stream_id
            0x00, 0x10, 0x80, 0x80, 0x05, // flags + header_len=5
            0x21, 0x00, 0x01, 0x00, 0x01, // PTS placeholder
        ];
        let fake_adts = [0xFFu8, 0xF1, 0x50, 0x80, 0x02, 0x1F, 0xFC, 0xAA, 0xBB];
        pes.extend_from_slice(&fake_adts);

        let mut ts = Vec::new();
        ts.extend_from_slice(&make_ts_packet(0x0000, true, &pat));
        ts.extend_from_slice(&make_ts_packet(0x0100, true, &pmt));
        ts.extend_from_slice(&make_ts_packet(0x0101, true, &pes));

        assert!(looks_like_mpeg_ts(&ts));
        let extracted = extract_audio_if_ts(&ts).expect("should extract audio");
        assert!(extracted.starts_with(&fake_adts));
    }
}
