//! A Matroska audio file that holds one MP3 track per talkgroup.
//!
//! The MP3 frames are copied into the file as they are, one block per frame,
//! so a player such as Audacity (through FFmpeg) shows every track on its
//! own. The file has no seek index; it is meant to be read from the start.

use crate::mp3::{Format, frames};

/// One audio track of the file.
pub struct MkaTrack<'a> {
    /// The track's title, such as the talkgroup's name.
    pub name: String,
    /// The format of the frames in `audio`.
    pub format: Format,
    /// Whole MP3 frames of `format`.
    pub audio: &'a [u8],
}

/// Time of a cluster boundary, in milliseconds.
const CLUSTER_MS: u64 = 5000;

/// An element with the shortest size field that fits.
fn element(id: u32, body: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    let len = body.len() as u64;
    let size_len = (1..8).find(|n| len < (1u64 << (7 * n)) - 1).unwrap_or(8);
    out.extend(size_bytes(len, size_len));
    out.extend(body);
    out
}

/// An element whose size field takes 8 bytes, so it can be written first.
fn element8(id: u32, body: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    out.extend(size_bytes(body.len() as u64, 8));
    out.extend(body);
    out
}

fn id_bytes(id: u32) -> Vec<u8> {
    id.to_be_bytes()
        .into_iter()
        .skip_while(|b| *b == 0)
        .collect()
}

fn size_bytes(len: u64, size_len: usize) -> Vec<u8> {
    let marked = len | (1u64 << (7 * size_len));
    marked.to_be_bytes()[8 - size_len..].to_vec()
}

fn uint(id: u32, value: u64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let skip = bytes.iter().take(7).take_while(|b| **b == 0).count();
    element(id, &bytes[skip..])
}

fn float(id: u32, value: f64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

/// The time of frame `index`, in milliseconds, rounded.
fn frame_ms(format: Format, index: usize) -> u64 {
    (index as u64 * format.frame_micros() + 500) / 1000
}

/// Writes `tracks` as a Matroska file, track numbers from 1 in the given order.
pub fn write(tracks: &[MkaTrack]) -> Vec<u8> {
    // A block names its track with a vint of at most 2 bytes.
    assert!(tracks.len() <= 16382, "too many tracks");
    let split: Vec<Vec<&[u8]>> = tracks
        .iter()
        .map(|t| frames(t.audio).map(|(_, f)| f).unwrap_or_default())
        .collect();

    let mut header = uint(0x4286, 1);
    header.extend(uint(0x42F7, 1));
    header.extend(uint(0x42F2, 4));
    header.extend(uint(0x42F3, 8));
    header.extend(element(0x4282, b"matroska"));
    header.extend(uint(0x4287, 4));
    header.extend(uint(0x4285, 2));
    let mut out = element(0x1A45DFA3, &header);

    let duration_ms = tracks
        .iter()
        .zip(&split)
        .map(|(t, f)| f.len() as f64 * t.format.frame_micros() as f64 / 1000.0)
        .fold(0.0, f64::max);
    let mut info = uint(0x2AD7B1, 1_000_000);
    info.extend(float(0x4489, duration_ms));
    info.extend(element(0x4D80, b"ScannerPulse"));
    info.extend(element(0x5741, b"ScannerPulse"));
    let mut segment = element(0x1549A966, &info);

    let mut entries = Vec::new();
    for (i, t) in tracks.iter().enumerate() {
        let number = i as u64 + 1;
        let mut audio = float(0xB5, f64::from(t.format.sample_rate()));
        audio.extend(uint(0x9F, if t.format.mono() { 1 } else { 2 }));
        let mut entry = uint(0xD7, number);
        entry.extend(uint(0x73C5, number));
        entry.extend(uint(0x83, 2));
        entry.extend(uint(0x9C, 0));
        entry.extend(element(0x86, b"A_MPEG/L3"));
        entry.extend(element(0x536E, t.name.as_bytes()));
        entry.extend(element(0x22B59C, b"und"));
        entry.extend(element(0xE1, &audio));
        entries.extend(element(0xAE, &entry));
    }
    segment.extend(element(0x1654AE6B, &entries));

    let mut blocks: Vec<(u64, u64, &[u8])> = Vec::new();
    for (i, (t, f)) in tracks.iter().zip(&split).enumerate() {
        for (n, frame) in f.iter().enumerate() {
            blocks.push((frame_ms(t.format, n), i as u64 + 1, frame));
        }
    }
    blocks.sort_by_key(|b| (b.0, b.1));
    for group in blocks.chunk_by(|a, b| a.0 / CLUSTER_MS == b.0 / CLUSTER_MS) {
        let start = group[0].0 / CLUSTER_MS * CLUSTER_MS;
        let mut cluster = uint(0xE7, start);
        for (ms, track, frame) in group {
            let mut body = size_bytes(*track, if *track < 127 { 1 } else { 2 });
            body.extend(((ms - start) as i16).to_be_bytes());
            body.push(0x80);
            body.extend(*frame);
            cluster.extend(element(0xA3, &body));
        }
        segment.extend(element8(0x1F43B675, &cluster));
    }

    out.extend(element8(0x18538067, &segment));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp3::{DEFAULT_FORMAT, silent_frame};

    const MASTERS: [u32; 6] = [
        0x1A45DFA3, 0x18538067, 0x1549A966, 0x1654AE6B, 0xAE, 0x1F43B675,
    ];
    const AUDIO: u32 = 0xE1;

    /// Every element, depth first, masters before their children.
    fn elements(data: &[u8]) -> Vec<(u32, &[u8])> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < data.len() {
            let id_len = data[at].leading_zeros() as usize + 1;
            let id = data[at..at + id_len]
                .iter()
                .fold(0u32, |n, b| (n << 8) | u32::from(*b));
            at += id_len;
            let size_len = data[at].leading_zeros() as usize + 1;
            let mut size = u64::from(data[at]) & (0xFF >> size_len);
            for b in &data[at + 1..at + size_len] {
                size = (size << 8) | u64::from(*b);
            }
            at += size_len;
            let body = &data[at..at + size as usize];
            at += size as usize;
            out.push((id, body));
            if MASTERS.contains(&id) || id == AUDIO {
                out.extend(elements(body));
            }
        }
        out
    }

    fn frame(i: usize) -> Vec<u8> {
        let mut f = silent_frame(DEFAULT_FORMAT);
        f[4] = i as u8;
        f[5] = (i >> 8) as u8;
        f
    }

    fn audio(n: usize) -> Vec<u8> {
        (0..n).flat_map(frame).collect()
    }

    fn ids(els: &[(u32, &[u8])], id: u32) -> Vec<Vec<u8>> {
        els.iter()
            .filter(|e| e.0 == id)
            .map(|e| e.1.to_vec())
            .collect()
    }

    fn two(audio: &[u8]) -> Vec<u8> {
        write(&[
            MkaTrack {
                name: "SysA 51 SysA-Simulcast".into(),
                format: DEFAULT_FORMAT,
                audio,
            },
            MkaTrack {
                name: "SysA 9 Fire".into(),
                format: DEFAULT_FORMAT,
                audio,
            },
        ])
    }

    #[test]
    fn tracks_are_named_and_typed() {
        let a = audio(3);
        let file = two(&a);
        let els = elements(&file);
        assert_eq!(ids(&els, 0xAE).len(), 2);
        assert_eq!(ids(&els, 0x86), vec![b"A_MPEG/L3".to_vec(); 2]);
        assert_eq!(
            ids(&els, 0x536E),
            vec![b"SysA 51 SysA-Simulcast".to_vec(), b"SysA 9 Fire".to_vec()]
        );
        assert_eq!(ids(&els, 0xB5), vec![16000f64.to_be_bytes().to_vec(); 2]);
        assert_eq!(ids(&els, 0x9F), vec![vec![1]; 2]);
        assert_eq!(ids(&els, 0x4282), vec![b"matroska".to_vec()]);
    }

    #[test]
    fn every_frame_is_a_block_at_its_time() {
        let a = audio(300);
        let file = two(&a);
        let els = elements(&file);
        let mut cluster = 0i64;
        let mut clusters = Vec::new();
        let mut blocks = Vec::new();
        for (id, body) in &els {
            match *id {
                0x1F43B675 => {}
                0xE7 => {
                    cluster = body.iter().fold(0i64, |n, b| (n << 8) | i64::from(*b));
                    clusters.push(cluster);
                }
                0xA3 => {
                    let track = body[0] & 0x7F;
                    let rel = i64::from(i16::from_be_bytes([body[1], body[2]]));
                    assert_eq!(body[3], 0x80);
                    blocks.push((track, cluster + rel, body[4..].to_vec()));
                }
                _ => {}
            }
        }
        assert_eq!(blocks.len(), 600);
        assert_eq!(clusters, vec![0, 5000, 10000]);
        let t2: Vec<_> = blocks.iter().filter(|b| b.0 == 2).collect();
        assert_eq!(t2[150].1, 5400);
        for (i, b) in t2.iter().enumerate() {
            assert_eq!(b.2, frame(i));
        }
    }

    #[test]
    fn the_duration_is_the_longest_track() {
        let a = audio(300);
        let file = two(&a);
        let els = elements(&file);
        assert_eq!(ids(&els, 0x4489), vec![10800f64.to_be_bytes().to_vec()]);
    }

    #[test]
    fn track_127_is_numbered_in_its_block() {
        let a = audio(1);
        let tracks: Vec<_> = (0..127)
            .map(|i| MkaTrack {
                name: i.to_string(),
                format: DEFAULT_FORMAT,
                audio: &a,
            })
            .collect();
        let file = write(&tracks);
        let els = elements(&file);
        let numbers: Vec<u64> = ids(&els, 0xA3)
            .iter()
            .map(|b| {
                if b[0] & 0x80 != 0 {
                    u64::from(b[0] & 0x7F)
                } else {
                    (u64::from(b[0] & 0x3F) << 8) | u64::from(b[1])
                }
            })
            .collect();
        assert_eq!(numbers, (1..=127).collect::<Vec<u64>>());
        assert_eq!(ids(&els, 0xD7).last().unwrap(), &vec![127]);
    }
}
