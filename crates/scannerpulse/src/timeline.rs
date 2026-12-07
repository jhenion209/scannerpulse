//! Calls laid out on a clock: each call's mp3 frames start at its transmission
//! time, on a grid of whole frames, with silence between calls, then cut into
//! clock hours.

use chrono::{DateTime, Duration, Offset, TimeZone, Utc};
use chrono_tz::Tz;

use crate::mp3::{self, DEFAULT_FORMAT, Format};

/// One clock hour of the output: `[start, end)`, shorter at the ends of the
/// range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hour {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// True for both passes of a local hour that occurs twice, when the clocks
    /// go back.
    pub repeated: bool,
}

/// One call to place.
#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    pub started_at: DateTime<Utc>,
    /// The file's bytes; `None` when it could not be read.
    pub audio: Option<&'a [u8]>,
}

/// The placed audio, one byte vector of whole frames per hour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub format: Format,
    /// `hours[i]` is the audio of the i-th [`Hour`] given to [`build`].
    pub hours: Vec<Vec<u8>>,
    /// Calls with no readable audio.
    pub missing: usize,
    /// Calls in a format other than the track's.
    pub skipped: usize,
    /// Calls that cut the tail off the call before.
    pub overlaps: usize,
}

fn offset_secs(t: DateTime<Utc>, zone: Tz) -> i64 {
    i64::from(
        zone.offset_from_utc_datetime(&t.naive_utc())
            .fix()
            .local_minus_utc(),
    )
}

/// The local wall-clock hour of `t`, as hours since the epoch.
fn local_hour(t: DateTime<Utc>, zone: Tz) -> i64 {
    (t.timestamp() + offset_secs(t, zone)).div_euclid(3600)
}

/// The hours of `[from, until)`, cut at every top of the local hour strictly
/// inside the range.
///
/// shortcut: assumes a zone's offset change falls on a top of the local hour,
/// which holds for every zone in use today.
pub fn hours(from: DateTime<Utc>, until: DateTime<Utc>, zone: Tz) -> Vec<Hour> {
    let mut cuts = vec![from];
    let mut at = from;
    loop {
        let off = offset_secs(at, zone);
        let next = (at.timestamp() + off).div_euclid(3600) * 3600 + 3600 - off;
        let Some(next) = DateTime::from_timestamp(next, 0) else {
            break;
        };
        if next >= until {
            break;
        }
        cuts.push(next);
        at = next;
    }
    cuts.push(until);
    let hour = Duration::hours(1);
    cuts.windows(2)
        .filter(|w| w[0] < w[1])
        .map(|w| {
            let mine = local_hour(w[0], zone);
            Hour {
                start: w[0],
                end: w[1],
                repeated: local_hour(w[0] - hour, zone) == mine
                    || local_hour(w[0] + hour, zone) == mine,
            }
        })
        .collect()
}

/// `n / d` rounded half away from zero; `d` is positive.
fn round_div(n: i64, d: i64) -> i64 {
    if n >= 0 {
        (n + d / 2) / d
    } else {
        -((-n + d / 2) / d)
    }
}

/// Lays the calls on a frame grid that starts at `from`, in `started_at`
/// order, and cuts it along `hours`.
///
/// The format is the first readable call's, else [`DEFAULT_FORMAT`]. A call
/// lands on the frame nearest its start; one that starts before the previous
/// call ends cuts that call's tail off; one that starts before `from` keeps
/// only the frames from `from` on. Gaps are silent frames. The grid ends at
/// the end of the last hour.
pub fn build(calls: &[Call], from: DateTime<Utc>, hours: &[Hour]) -> Track {
    let mut order: Vec<&Call> = calls.iter().collect();
    order.sort_by_key(|c| c.started_at);
    let parsed: Vec<_> = order
        .iter()
        .map(|c| c.audio.and_then(mp3::frames))
        .collect();
    let format = parsed
        .iter()
        .flatten()
        .next()
        .map_or(DEFAULT_FORMAT, |(f, _)| *f);
    let silence = mp3::silent_frame(format);
    let frame = i64::try_from(format.frame_micros()).expect("a frame is short");
    let off = |t: DateTime<Utc>| -> i64 {
        let micros = (t - from)
            .num_microseconds()
            .expect("a range of years fits");
        round_div(micros, frame)
    };
    let total = hours
        .last()
        .map_or(0, |h| usize::try_from(off(h.end)).unwrap_or(0));

    let mut track = Track {
        format,
        hours: Vec::new(),
        missing: 0,
        skipped: 0,
        overlaps: 0,
    };
    let mut grid: Vec<&[u8]> = Vec::new();
    for (call, parsed) in order.iter().zip(&parsed) {
        let Some((f, frames)) = parsed else {
            track.missing += 1;
            continue;
        };
        if *f != format {
            track.skipped += 1;
            continue;
        }
        let pos = off(call.started_at);
        let skip = usize::try_from(-pos).unwrap_or(0);
        let start = usize::try_from(pos).unwrap_or(0);
        if start >= total {
            continue;
        }
        if start < grid.len() {
            track.overlaps += 1;
            grid.truncate(start);
        }
        grid.resize(start, &silence);
        grid.extend(frames.iter().skip(skip));
    }
    grid.resize(total, &silence);
    grid.truncate(total);
    track.hours = hours
        .iter()
        .map(|h| {
            let (a, b) = (off(h.start), off(h.end));
            grid[usize::try_from(a).unwrap_or(0)..usize::try_from(b).unwrap_or(0)].concat()
        })
        .collect();
    track
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: Format = DEFAULT_FORMAT;

    fn t0() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2031, 3, 1, 12, 0, 0).unwrap()
    }

    fn secs(n: i64) -> Duration {
        Duration::seconds(n)
    }

    /// `n` frames of `F` with a body that differs from silence.
    fn call_audio(n: usize) -> Vec<u8> {
        let mut frame = mp3::silent_frame(F);
        frame[4..].fill(0x11);
        frame.repeat(n)
    }

    /// Every frame of `hour` inside `range` is a call frame, every other one
    /// is silence.
    fn assert_frames(hour: &[u8], range: std::ops::Range<usize>) {
        let silence = mp3::silent_frame(F);
        let sound = call_audio(1);
        for (i, c) in hour.chunks(F.frame_len()).enumerate() {
            let want = if range.contains(&i) { &sound } else { &silence };
            assert_eq!(c, &want[..], "frame {i}");
        }
    }

    fn run(calls: &[Call], from: DateTime<Utc>, until: DateTime<Utc>) -> Track {
        build(calls, from, &hours(from, until, Tz::UTC))
    }

    #[test]
    fn a_call_lands_on_its_frame() {
        let audio = call_audio(5);
        let calls = [Call {
            started_at: t0() + secs(10),
            audio: Some(&audio),
        }];
        let track = run(&calls, t0(), t0() + secs(60));
        assert_eq!(track.hours.len(), 1);
        assert_eq!(track.hours[0].len(), 1667 * F.frame_len());
        assert_frames(&track.hours[0], 278..283);
    }

    #[test]
    fn an_overlap_cuts_the_earlier_tail() {
        let a = call_audio(100);
        let b = call_audio(5);
        let calls = [
            Call {
                started_at: t0() + secs(2),
                audio: Some(&b),
            },
            Call {
                started_at: t0(),
                audio: Some(&a),
            },
        ];
        let track = run(&calls, t0(), t0() + secs(60));
        assert_eq!(track.overlaps, 1);
        // A fills 0..56, B follows at 56..61.
        assert_frames(&track.hours[0], 0..61);
    }

    #[test]
    fn a_call_crossing_the_hour_continues() {
        let from = t0() + Duration::minutes(59);
        let audio = call_audio(100);
        let calls = [Call {
            started_at: from + secs(59),
            audio: Some(&audio),
        }];
        let track = run(&calls, from, from + Duration::minutes(2));
        assert_eq!(track.hours.len(), 2);
        assert_eq!(track.hours[0].len(), 1667 * F.frame_len());
        // off(until) = round(120 s / 36 ms) = 3333, so 3333 - 1667 frames.
        assert_eq!(track.hours[1].len(), 1666 * F.frame_len());
        assert_frames(&track.hours[0], 1639..1667);
        assert_frames(&track.hours[1], 0..72);
    }

    #[test]
    fn a_call_on_the_hour_opens_the_next_file() {
        let from = t0() + Duration::minutes(59);
        let audio = call_audio(3);
        let calls = [Call {
            started_at: from + secs(60),
            audio: Some(&audio),
        }];
        let track = run(&calls, from, from + Duration::minutes(2));
        assert_frames(&track.hours[0], 0..0);
        assert_frames(&track.hours[1], 0..3);
    }

    #[test]
    fn a_call_begun_before_from_keeps_its_tail() {
        let audio = call_audio(100);
        let calls = [Call {
            started_at: t0() - secs(1),
            audio: Some(&audio),
        }];
        let track = run(&calls, t0(), t0() + secs(60));
        assert_frames(&track.hours[0], 0..72);
    }

    #[test]
    fn other_formats_and_unreadable_calls_are_counted() {
        let first = call_audio(2);
        let mut frame = mp3::silent_frame(F);
        frame[2] = 0x48;
        frame.resize(144, 0);
        let other = frame.repeat(2);
        let calls = [
            Call {
                started_at: t0() + secs(1),
                audio: Some(&first),
            },
            Call {
                started_at: t0() + secs(5),
                audio: Some(&other),
            },
            Call {
                started_at: t0() + secs(9),
                audio: None,
            },
        ];
        let track = run(&calls, t0(), t0() + secs(60));
        assert_eq!((track.skipped, track.missing, track.overlaps), (1, 1, 0));
        assert_frames(&track.hours[0], 28..30);
    }

    #[test]
    fn an_empty_range_is_silence_of_the_default_format() {
        let track = run(&[], t0(), t0() + Duration::hours(2));
        assert_eq!(track.format, DEFAULT_FORMAT);
        let want = mp3::silent_frame(F).repeat(100_000);
        assert_eq!(track.hours, vec![want.clone(), want]);
    }

    #[test]
    fn the_repeated_hour_is_split_and_named_apart() {
        let at = |h, m| Utc.with_ymd_and_hms(2026, 11, 1, h, m, 0).unwrap();
        let got = hours(at(5, 30), at(8, 30), chrono_tz::America::Chicago);
        let want = [
            (at(5, 30), at(6, 0), false),
            (at(6, 0), at(7, 0), true),
            (at(7, 0), at(8, 0), true),
            (at(8, 0), at(8, 30), false),
        ]
        .map(|(start, end, repeated)| Hour {
            start,
            end,
            repeated,
        });
        assert_eq!(got, want);
    }
}
