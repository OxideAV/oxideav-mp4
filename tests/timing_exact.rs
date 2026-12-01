//! The muxer keeps time exactly: every packet comes back from a
//! written file with the presentation time, decode time and duration
//! it went in with, whatever the frame rate, the clock the packets are
//! stamped in, the layout, and whether the packets state durations or
//! arrive reordered. The media timescale follows the documented rule,
//! and the header durations and edit lists agree with the samples.
//!
//! The tool-free twin of `tests/blackbox_timing.rs`, which holds the
//! same timelines to a black-box reader.

use std::io::{Cursor, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

use oxideav_core::{
    CodecId, CodecParameters, Demuxer, Muxer, NullCodecResolver, Packet, Rational, StreamInfo,
    TimeBase, WriteSeek,
};
use oxideav_mp4::{FragmentCadence, FragmentedOptions, Mp4MuxerOptions};

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Cursor<Vec<u8>>>>);

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Seek for Sink {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.lock().unwrap().seek(pos)
    }
}

const RATES: [(i64, i64); 10] = [
    (24000, 1001),
    (24, 1),
    (25, 1),
    (30000, 1001),
    (30, 1),
    (48, 1),
    (50, 1),
    (60000, 1001),
    (60, 1),
    (120, 1),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Clock {
    /// One tick a frame: `1/24`, `1001/30000`.
    Frame,
    /// Milliseconds, every timestamp rounded.
    Millis,
    /// `1/90000`, rounded where a frame is not a whole number of ticks.
    Ninety,
    /// `1/30000` with 1001-tick frames; `1/24000` with 1000-tick ones.
    Fine,
}

impl Clock {
    fn time_base(self, (num, den): (i64, i64)) -> TimeBase {
        match self {
            Clock::Frame => TimeBase::new(den, num),
            Clock::Millis => TimeBase::new(1, 1000),
            Clock::Ninety => TimeBase::new(1, 90_000),
            Clock::Fine if den == 1 => TimeBase::new(1, num * 1000),
            Clock::Fine => TimeBase::new(1, num),
        }
    }

    /// The media timescale the rule gives a stream on this clock.
    fn timescale(self, (num, den): (i64, i64)) -> u32 {
        match self {
            Clock::Frame => num as u32,
            Clock::Millis => 1000,
            Clock::Ninety => 90_000,
            Clock::Fine if den == 1 => (num * 1000) as u32,
            Clock::Fine => num as u32,
        }
    }

    fn stamp(self, (num, den): (i64, i64), units: i64) -> i64 {
        let nearest = |scale: i64| (2 * units * scale * den + num).div_euclid(2 * num);
        match self {
            Clock::Frame => units,
            Clock::Millis => nearest(1000),
            Clock::Ninety => nearest(90_000),
            Clock::Fine if den == 1 => units * 1000,
            Clock::Fine => units * den,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Layout {
    Progressive,
    Faststart,
    FragmentedSeconds,
    FragmentedPackets,
    FragmentedKey,
}

impl Layout {
    fn options(self) -> Mp4MuxerOptions {
        let frag = |c| Some(FragmentedOptions::default().with_cadence(c));
        let base = Mp4MuxerOptions::default();
        match self {
            Layout::Progressive => base,
            Layout::Faststart => base.with_faststart(true),
            Layout::FragmentedSeconds => {
                base.with_fragmented(frag(FragmentCadence::EverySeconds(1.0)))
            }
            Layout::FragmentedPackets => {
                base.with_fragmented(frag(FragmentCadence::EveryNPackets(7)))
            }
            Layout::FragmentedKey => base.with_fragmented(frag(FragmentCadence::EveryKeyframe)),
        }
    }
}

#[derive(Clone, Debug)]
struct Case {
    rate: (i64, i64),
    clock: Clock,
    variable: bool,
    reordered: bool,
    durations: bool,
    audio: Option<u32>,
    frames: usize,
    start: i64,
    layout: Layout,
}

/// `(pts, dts, duration)` in the stream's time base.
type Stamp = (i64, i64, Option<i64>);

struct Timeline {
    streams: Vec<StreamInfo>,
    packets: Vec<Packet>,
    stamps: Vec<Vec<Stamp>>,
}

/// Presentation rank of each packet of a 12-frame group in decode
/// order: I P B B P B B P B B P B.
const RANKS: [i64; 12] = [0, 3, 1, 2, 6, 4, 5, 9, 7, 8, 11, 10];

fn video_stream(tb: TimeBase) -> StreamInfo {
    let mut params = CodecParameters::video(CodecId::new("mjpeg"));
    params.width = Some(16);
    params.height = Some(16);
    StreamInfo {
        index: 0,
        time_base: tb,
        duration: None,
        start_time: None,
        params,
    }
}

fn audio_stream(rate: u32) -> StreamInfo {
    let mut params = CodecParameters::audio(CodecId::new("mp3"));
    params.sample_rate = Some(rate);
    params.channels = Some(1);
    StreamInfo {
        index: 1,
        time_base: TimeBase::new(1, i64::from(rate)),
        duration: None,
        start_time: None,
        params,
    }
}

fn build(case: &Case) -> Timeline {
    let n = case.frames;
    let mut order: Vec<usize> = (0..n).collect();
    let key = |k: usize| {
        if case.reordered {
            (k / 12) as i64 * 12 + RANKS[k % 12]
        } else {
            k as i64
        }
    };
    order.sort_by_key(|&k| key(k));
    let mut rank = vec![0i64; n];
    for (r, &k) in order.iter().enumerate() {
        rank[k] = r as i64;
    }
    let depth = (0..n).map(|k| k as i64 - rank[k]).max().unwrap_or(0).max(0);
    let mut at = Vec::with_capacity(n + 1);
    let mut seed = 0x2545_F491u32;
    let mut t = case.start;
    for _ in 0..=n {
        at.push(t);
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        t += if case.variable {
            [1, 1, 1, 2, 3, 5][(seed >> 24) as usize % 6]
        } else {
            1
        };
    }
    let unit = |j: i64| {
        if j < 0 {
            case.start + j
        } else {
            at[j as usize]
        }
    };
    let stamp = |j: i64| case.clock.stamp(case.rate, unit(j));
    let tb = case.clock.time_base(case.rate);
    let mut vstamps = Vec::with_capacity(n);
    let mut packets = Vec::with_capacity(n);
    for (k, &r) in rank.iter().enumerate() {
        let pts = stamp(r);
        let dts = stamp(k as i64 - depth);
        let duration = case.durations.then(|| stamp(r + 1) - pts);
        let mut p = Packet::new(0, tb, vec![k as u8; 3 + k % 5]);
        p.pts = Some(pts);
        p.dts = Some(dts);
        p.duration = duration;
        p.flags.keyframe = k % 12 == 0;
        vstamps.push((pts, dts, duration));
        packets.push(p);
    }
    let mut streams = vec![video_stream(tb)];
    let mut stamps = vec![vstamps];
    if let Some(rate) = case.audio {
        let astream = audio_stream(rate);
        let atb = astream.time_base;
        let r = tb.as_rational();
        let end = (i128::from(stamp(n as i64)) * i128::from(r.num) * i128::from(rate)
            / i128::from(r.den)) as i64;
        let count = (end / 1024).max(2) as usize;
        let mut astamps = Vec::with_capacity(count);
        let mut merged = Vec::with_capacity(packets.len() + count);
        let mut video = packets.into_iter().peekable();
        for k in 0..count {
            let pts = k as i64 * 1024;
            while video.peek().is_some_and(|v| {
                i128::from(v.dts.unwrap()) * i128::from(r.num) * i128::from(rate)
                    <= i128::from(pts) * i128::from(r.den)
            }) {
                merged.push(video.next().unwrap());
            }
            let mut p = Packet::new(1, atb, vec![k as u8; 40 + k % 3]);
            p.pts = Some(pts);
            p.dts = Some(pts);
            p.duration = Some(1024);
            p.flags.keyframe = true;
            astamps.push((pts, pts, Some(1024)));
            merged.push(p);
        }
        merged.extend(video);
        packets = merged;
        streams.push(astream);
        stamps.push(astamps);
    }
    Timeline {
        streams,
        packets,
        stamps,
    }
}

fn mux(tl: &Timeline, options: Mp4MuxerOptions) -> Vec<u8> {
    let sink = Sink::default();
    let ws: Box<dyn WriteSeek> = Box::new(sink.clone());
    let mut m: Box<dyn Muxer> =
        oxideav_mp4::muxer::open_with_options(ws, &tl.streams, options).expect("open");
    m.write_header().expect("header");
    for p in &tl.packets {
        m.write_packet(p).expect("packet");
    }
    m.write_trailer().expect("trailer");
    drop(m);
    let bytes = sink.0.lock().unwrap();
    bytes.get_ref().clone()
}

struct Read {
    streams: Vec<StreamInfo>,
    packets: Vec<Vec<Stamp>>,
}

fn demux(bytes: Vec<u8>) -> Read {
    let mut d = oxideav_mp4::demux::open_typed(Box::new(Cursor::new(bytes)), &NullCodecResolver)
        .expect("demux open");
    let streams = d.streams().to_vec();
    let mut packets = vec![Vec::new(); streams.len()];
    loop {
        match d.next_packet() {
            Ok(p) => packets[p.stream_index as usize].push((
                p.pts.expect("pts"),
                p.dts.expect("dts"),
                p.duration,
            )),
            Err(e) if e.is_eof() => break,
            Err(e) => panic!("next_packet: {e}"),
        }
    }
    Read { streams, packets }
}

/// `a` units of `ta` and `b` units of `tb` are the same time.
fn same(a: i64, ta: TimeBase, b: i64, tb: TimeBase) -> bool {
    let (ra, rb) = (ta.as_rational(), tb.as_rational());
    i128::from(a) * i128::from(ra.num) * i128::from(rb.den)
        == i128::from(b) * i128::from(rb.num) * i128::from(ra.den)
}

/// Hold what the demuxer reads back to the timeline. The duration a
/// file can hold is the step to the next decode time, so a stated
/// duration that is another (variable durations under reordering, a
/// rounded clock) is not compared; the last packet's is its own, else
/// the one before it.
fn check(name: &str, tl: &Timeline, got: &Read) {
    assert_eq!(got.streams.len(), tl.streams.len(), "{name}: streams");
    for (i, (packets, want)) in got.packets.iter().zip(&tl.stamps).enumerate() {
        let tb = tl.streams[i].time_base;
        let gtb = got.streams[i].time_base;
        assert_eq!(packets.len(), want.len(), "{name}: stream {i} packets");
        for (k, (g, w)) in packets.iter().zip(want).enumerate() {
            assert!(
                same(g.0, gtb, w.0, tb) && same(g.1, gtb, w.1, tb),
                "{name}: stream {i} packet {k}: {g:?} at {gtb:?}, want {w:?} at {tb:?}"
            );
            let step = want.get(k + 1).map(|next| next.1 - w.1);
            let expect = match (w.2, step) {
                (Some(d), Some(s)) if d != s => None,
                (Some(d), _) => Some(d),
                (None, Some(s)) => Some(s),
                (None, None) => (k > 0).then(|| w.1 - want[k - 1].1),
            };
            if let Some(e) = expect {
                assert!(
                    g.2.is_some_and(|d| same(d, gtb, e, tb)),
                    "{name}: stream {i} packet {k}: duration {:?} at {gtb:?}, want {e} at {tb:?}",
                    g.2
                );
            }
        }
    }
}

#[test]
fn every_timeline_reads_back_exactly() {
    let clocks = [Clock::Frame, Clock::Millis, Clock::Ninety, Clock::Fine];
    let layouts = [
        Layout::Progressive,
        Layout::Faststart,
        Layout::FragmentedSeconds,
        Layout::FragmentedPackets,
        Layout::FragmentedKey,
    ];
    let mut n = 0usize;
    for rate in RATES {
        for clock in clocks {
            for layout in layouts {
                for shape in 0..16 {
                    n += 1;
                    let case = Case {
                        rate,
                        clock,
                        variable: shape & 1 != 0,
                        reordered: shape & 2 != 0,
                        durations: shape & 4 != 0,
                        audio: (shape & 8 != 0).then_some([44_100, 48_000][n % 2]),
                        frames: [1, 2, 3, 13, 50, 97][n % 6],
                        start: [0, 0, 1, 7][n % 4],
                        layout,
                    };
                    let tl = build(&case);
                    let bytes = mux(&tl, case.layout.options());
                    let got = demux(bytes);
                    let name = format!("{case:?}");
                    check(&name, &tl, &got);
                    // The media timescale is the stream's own clock.
                    let want = TimeBase::new(1, i64::from(clock.timescale(rate)));
                    assert_eq!(got.streams[0].time_base, want, "{name}");
                }
            }
        }
    }
    assert_eq!(n, 10 * 4 * 5 * 16);
}

/// The first box named `name` in `data`, as `(body, version)` for the
/// boxes below, searching containers depth first.
fn find<'a>(data: &'a [u8], name: &[u8; 4], nth: usize) -> Option<&'a [u8]> {
    fn walk<'a>(data: &'a [u8], name: &[u8; 4], left: &mut usize) -> Option<&'a [u8]> {
        let mut at = 0;
        while at + 8 <= data.len() {
            let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            if size < 8 || at + size > data.len() {
                return None;
            }
            let kind = &data[at + 4..at + 8];
            let body = &data[at + 8..at + size];
            if kind == name {
                if *left == 0 {
                    return Some(body);
                }
                *left -= 1;
            } else if [&b"moov"[..], b"trak", b"mdia", b"minf", b"stbl", b"edts"].contains(&kind)
                && let Some(found) = walk(body, name, left)
            {
                return Some(found);
            }
            at += size;
        }
        None
    }
    let mut left = nth;
    walk(data, name, &mut left)
}

fn be32(b: &[u8]) -> u64 {
    u64::from(u32::from_be_bytes(b[..4].try_into().unwrap()))
}

fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes(b[..8].try_into().unwrap())
}

/// `(timescale, duration)` of an `mvhd` / `mdhd` body.
fn header(body: &[u8]) -> (u64, u64) {
    if body[0] == 1 {
        (be32(&body[20..]), be64(&body[24..]))
    } else {
        (be32(&body[12..]), be32(&body[16..]))
    }
}

fn tkhd_duration(body: &[u8]) -> u64 {
    if body[0] == 1 {
        be64(&body[28..])
    } else {
        be32(&body[20..])
    }
}

/// `(segment_duration, media_time)` entries of an `elst` body.
fn elst(body: &[u8]) -> Vec<(u64, i64)> {
    let count = be32(&body[4..]) as usize;
    (0..count)
        .map(|k| {
            if body[0] == 1 {
                let e = &body[8 + k * 20..];
                (be64(e), be64(&e[8..]) as i64)
            } else {
                let e = &body[8 + k * 12..];
                (be32(e), i64::from(be32(&e[4..]) as u32 as i32))
            }
        })
        .collect()
}

fn stts(body: &[u8]) -> Vec<(u64, u64)> {
    let count = be32(&body[4..]) as usize;
    (0..count)
        .map(|k| (be32(&body[8 + k * 8..]), be32(&body[12 + k * 8..])))
        .collect()
}

/// The issue this file exists for: 25 frames on a `1/24` clock are a
/// 24-tick-a-second track of one-tick samples, not 41 ms ones.
#[test]
fn twenty_four_frames_a_second_is_written_as_such() {
    let case = Case {
        rate: (24, 1),
        clock: Clock::Frame,
        variable: false,
        reordered: false,
        durations: true,
        audio: None,
        frames: 25,
        start: 0,
        layout: Layout::Progressive,
    };
    let bytes = mux(&build(&case), Mp4MuxerOptions::default());
    assert_eq!(header(find(&bytes, b"mdhd", 0).unwrap()), (24, 25));
    assert_eq!(stts(find(&bytes, b"stts", 0).unwrap()), [(25, 1)]);
    // 25/24 s in the movie timescale, to the nearest tick.
    let (movie, duration) = header(find(&bytes, b"mvhd", 0).unwrap());
    assert_eq!((movie, duration), (1000, 1042));
    assert_eq!(tkhd_duration(find(&bytes, b"tkhd", 0).unwrap()), 1042);
    // The caller's timescale: 512-tick samples at 12288.
    let options = Mp4MuxerOptions::default().with_track_timescale(0, 12_288);
    let bytes = mux(&build(&case), options);
    assert_eq!(
        header(find(&bytes, b"mdhd", 0).unwrap()),
        (12_288, 25 * 512)
    );
    assert_eq!(stts(find(&bytes, b"stts", 0).unwrap()), [(25, 512)]);
}

#[test]
fn ntsc_rates_are_exact() {
    for (rate, scale) in [((24000, 1001), 24_000), ((30000, 1001), 30_000)] {
        for clock in [Clock::Frame, Clock::Fine] {
            let case = Case {
                rate,
                clock,
                variable: false,
                reordered: false,
                durations: true,
                audio: None,
                frames: 300,
                start: 0,
                layout: Layout::Progressive,
            };
            let bytes = mux(&build(&case), Mp4MuxerOptions::default());
            assert_eq!(
                header(find(&bytes, b"mdhd", 0).unwrap()),
                (scale, 300 * 1001)
            );
            assert_eq!(stts(find(&bytes, b"stts", 0).unwrap()), [(300, 1001)]);
        }
    }
}

/// A timescale the timestamps are not whole ticks of: each decode
/// time is the nearest tick to its own timestamp, so the error stays
/// within half a tick however long the track.
#[test]
fn a_coarser_timescale_rounds_without_drift() {
    let case = Case {
        rate: (30000, 1001),
        clock: Clock::Frame,
        variable: false,
        reordered: false,
        durations: true,
        audio: None,
        frames: 5000,
        start: 0,
        layout: Layout::Progressive,
    };
    let tl = build(&case);
    for layout in [Layout::Progressive, Layout::FragmentedSeconds] {
        let bytes = mux(&tl, layout.options().with_track_timescale(0, 1000));
        let got = demux(bytes);
        assert_eq!(got.streams[0].time_base, TimeBase::new(1, 1000));
        for (k, p) in got.packets[0].iter().enumerate() {
            let exact = k as i64 * 1001 * 1000;
            let nearest = (2 * exact + 30_000).div_euclid(60_000);
            assert_eq!(p.1, nearest, "{layout:?}: decode time of frame {k}");
        }
    }
    // The same choice as a stream option, the way a muxer opened by
    // name through the registry is told; the muxer option wins.
    let mut registry = tl.streams.clone();
    registry[0].params.options.insert("mp4.timescale", "1000");
    for (options, want) in [
        (Mp4MuxerOptions::default(), 1000),
        (Mp4MuxerOptions::default().with_track_timescale(0, 600), 600),
    ] {
        let named = Timeline {
            streams: registry.clone(),
            packets: tl.packets.clone(),
            stamps: Vec::new(),
        };
        let got = demux(mux(&named, options));
        assert_eq!(got.streams[0].time_base, TimeBase::new(1, want));
    }
    for bad in ["0", "-5", "fast", "4294967296"] {
        let mut streams = tl.streams.clone();
        streams[0].params.options.insert("mp4.timescale", bad);
        for options in [
            Mp4MuxerOptions::default(),
            Layout::FragmentedSeconds.options(),
        ] {
            let ws: Box<dyn WriteSeek> = Box::new(Sink::default());
            assert!(
                oxideav_mp4::muxer::open_with_options(ws, &streams, options).is_err(),
                "{bad}"
            );
        }
    }
    // An invalid choice is refused at open.
    let sink = Sink::default();
    for options in [
        Mp4MuxerOptions::default().with_track_timescale(0, 0),
        Mp4MuxerOptions::default().with_track_timescale(3, 1000),
    ] {
        let ws: Box<dyn WriteSeek> = Box::new(sink.clone());
        assert!(oxideav_mp4::muxer::open_with_options(ws, &tl.streams, options).is_err());
    }
}

/// A stream whose clock cannot be written as it is takes a multiple of
/// its frame rate.
#[test]
fn a_nanosecond_clock_follows_the_frame_rate() {
    let tb = TimeBase::new(1, 1_000_000_000);
    let mut stream = video_stream(tb);
    stream.params.frame_rate = Some(Rational::new(30_000, 1001));
    let mut packets = Vec::new();
    for k in 0..100i64 {
        // Nanoseconds, rounded down by whoever stamped them.
        let ns = k * 1_001_000_000_000 / 30_000;
        let mut p = Packet::new(0, tb, vec![0; 4]);
        p.pts = Some(ns);
        p.dts = Some(ns);
        p.flags.keyframe = true;
        packets.push(p);
    }
    let tl = Timeline {
        streams: vec![stream],
        packets,
        stamps: Vec::new(),
    };
    let bytes = mux(&tl, Mp4MuxerOptions::default());
    assert_eq!(
        header(find(&bytes, b"mdhd", 0).unwrap()),
        (30_000, 100 * 1001)
    );
    assert_eq!(stts(find(&bytes, b"stts", 0).unwrap()), [(100, 1001)]);
}

/// Header durations and the automatic edit list agree with the
/// samples, each in its own timescale (ISO/IEC 14496-12 §8.2.2,
/// §8.3.2, §8.4.2, §8.6.6).
#[test]
fn headers_and_edit_lists_agree_with_the_samples() {
    for (rate, clock) in [
        ((24000, 1001), Clock::Frame),
        ((25, 1), Clock::Ninety),
        ((60, 1), Clock::Frame),
    ] {
        for start in [0, 9] {
            let case = Case {
                rate,
                clock,
                variable: false,
                reordered: true,
                durations: true,
                audio: Some(44_100),
                frames: 48,
                start,
                layout: Layout::Progressive,
            };
            let tl = build(&case);
            let bytes = mux(&tl, Mp4MuxerOptions::default());
            let name = format!("{case:?}");
            let (movie, movie_duration) = header(find(&bytes, b"mvhd", 0).unwrap());
            let (scale, media_duration) = header(find(&bytes, b"mdhd", 0).unwrap());
            assert_eq!(scale, u64::from(clock.timescale(rate)), "{name}");
            // mdhd: the sum of the sample durations.
            let sum: u64 = stts(find(&bytes, b"stts", 0).unwrap())
                .iter()
                .map(|(n, d)| n * d)
                .sum();
            assert_eq!(media_duration, sum, "{name}");
            let frame = clock.stamp(rate, 1) as u64 * scale * tl.streams[0].time_base.num() as u64
                / tl.streams[0].time_base.den() as u64;
            assert_eq!(sum, 48 * frame, "{name}");
            // The movie timescale holds every edit exactly.
            assert_eq!(movie % scale, 0, "{name}: movie timescale {movie}");
            let edits = elst(find(&bytes, b"elst", 0).unwrap());
            let to_movie = |media: u64| media * (movie / scale);
            // Reordering delays decoding by one frame: the media edit
            // starts one frame in and lasts the 48 presented frames; a
            // delayed start is an empty edit ahead of it.
            let media = edits.last().unwrap();
            assert_eq!(*media, (to_movie(48 * frame), frame as i64), "{name}");
            if start == 0 {
                assert_eq!(edits.len(), 1, "{name}");
            } else {
                assert_eq!(edits[0], (to_movie(9 * frame), -1), "{name}");
            }
            // tkhd: the sum of the edits; mvhd: the longest track.
            let total: u64 = edits.iter().map(|e| e.0).sum();
            let video_track = tkhd_duration(find(&bytes, b"tkhd", 0).unwrap());
            let audio_track = tkhd_duration(find(&bytes, b"tkhd", 1).unwrap());
            assert_eq!(video_track, total, "{name}");
            assert_eq!(movie_duration, video_track.max(audio_track), "{name}");
            // The audio track (no edit list): its media duration.
            let (arate, aduration) = header(find(&bytes, b"mdhd", 1).unwrap());
            assert_eq!(arate, 44_100, "{name}");
            let nearest = (2 * aduration * movie + arate) / (2 * arate);
            assert_eq!(audio_track, nearest, "{name}");
        }
    }
}

/// Two hours: nothing drifts, and durations past 32 bits take the
/// 64-bit box versions.
#[test]
fn two_hours_stay_exact() {
    for (rate, clock, audio, layout) in [
        ((24000, 1001), Clock::Millis, 44_100, Layout::Progressive),
        (
            (60000, 1001),
            Clock::Frame,
            48_000,
            Layout::FragmentedSeconds,
        ),
        ((120, 1), Clock::Ninety, 48_000, Layout::Faststart),
    ] {
        let case = Case {
            rate,
            clock,
            variable: false,
            reordered: true,
            durations: true,
            audio: Some(audio),
            frames: (7200 * rate.0 / rate.1) as usize,
            start: 0,
            layout,
        };
        let tl = build(&case);
        let got = demux(mux(&tl, case.layout.options()));
        check(&format!("{case:?}"), &tl, &got);
        // Both tracks end within one audio packet of each other.
        let end = |i: usize| {
            let (p, _, d) = *got.packets[i].iter().max_by_key(|p| p.0).unwrap();
            let r = got.streams[i].time_base.as_rational();
            (p + d.unwrap()) as f64 * r.num as f64 / r.den as f64
        };
        assert!((end(0) - end(1)).abs() < 1024.0 / 44_100.0 + 1e-9);
    }
    // A microsecond clock for 2 h 23 min: 8.6e9 ticks.
    let tb = TimeBase::new(1, 1_000_000);
    let mut packets = Vec::new();
    let mut stamps = Vec::new();
    for k in 0..43i64 {
        let t = k * 200_000_000;
        let mut p = Packet::new(0, tb, vec![0; 4]);
        p.pts = Some(t);
        p.dts = Some(t);
        p.duration = Some(200_000_000);
        p.flags.keyframe = true;
        packets.push(p);
        stamps.push((t, t, Some(200_000_000)));
    }
    let tl = Timeline {
        streams: vec![video_stream(tb)],
        packets,
        stamps: vec![stamps],
    };
    for layout in [
        Layout::Progressive,
        Layout::Faststart,
        Layout::FragmentedPackets,
    ] {
        let bytes = mux(&tl, layout.options());
        if layout != Layout::FragmentedPackets {
            let mdhd = find(&bytes, b"mdhd", 0).unwrap();
            assert_eq!(mdhd[0], 1, "64-bit media header");
            assert_eq!(header(mdhd), (1_000_000, 8_600_000_000));
            // 8 600 000 ms fits the 32-bit movie and track headers.
            assert_eq!(header(find(&bytes, b"mvhd", 0).unwrap()), (1000, 8_600_000));
        }
        let got = demux(bytes);
        check(&format!("{layout:?}"), &tl, &got);
    }
}

/// Timestamps decide where a sample sits; stated durations that do
/// not add up to them (here: gaps between subtitle-like samples) do
/// not move anything.
#[test]
fn gaps_between_samples_are_kept() {
    let tb = TimeBase::new(1, 1000);
    let times = [(0, 400), (1000, 250), (1250, 100), (5000, 2000), (9000, 10)];
    let mut packets = Vec::new();
    for (t, d) in times {
        let mut p = Packet::new(0, tb, vec![1; 4]);
        p.pts = Some(t);
        p.dts = Some(t);
        p.duration = Some(d);
        p.flags.keyframe = true;
        packets.push(p);
    }
    let tl = Timeline {
        streams: vec![video_stream(tb)],
        packets,
        stamps: Vec::new(),
    };
    for layout in [
        Layout::Progressive,
        Layout::FragmentedPackets,
        Layout::FragmentedSeconds,
    ] {
        let got = demux(mux(&tl, layout.options()));
        let read: Vec<i64> = got.packets[0].iter().map(|p| p.0).collect();
        assert_eq!(read, [0, 1000, 1250, 5000, 9000], "{layout:?}");
        // The last sample keeps its own duration.
        assert_eq!(got.packets[0][4].2, Some(10), "{layout:?}");
    }
}

/// The fragment indexes speak of presentation times (ISO/IEC 14496-12
/// §8.16.3.3, §8.8.10.3): under reordering the first frame is decoded
/// one frame period before it is shown.
#[test]
fn fragment_indexes_hold_presentation_times() {
    let case = Case {
        rate: (30000, 1001),
        clock: Clock::Frame,
        variable: false,
        reordered: true,
        durations: true,
        audio: None,
        frames: 48,
        start: 0,
        layout: Layout::FragmentedKey,
    };
    let bytes = mux(&build(&case), case.layout.options());
    let d = oxideav_mp4::demux::open_typed(Box::new(Cursor::new(bytes)), &NullCodecResolver)
        .expect("demux open");
    // Four 12-frame fragments, each opening on its key frame, which is
    // presented first: media time 0 is the first decode time, one
    // frame (1001 ticks) ahead of the first presentation time.
    let sidx: Vec<(u64, u32)> = d
        .sidxes()
        .iter()
        .map(|s| {
            (
                s.earliest_presentation_time,
                s.references[0].subsegment_duration,
            )
        })
        .collect();
    let want: Vec<(u64, u32)> = (0..4).map(|k| (1001 + k * 12 * 1001, 12 * 1001)).collect();
    assert_eq!(sidx, want);
    let tfra: Vec<u64> = d.tfras()[0].entries.iter().map(|e| e.time).collect();
    let want: Vec<u64> = (0..4).map(|k| 1001 + k * 12 * 1001).collect();
    assert_eq!(tfra, want);
}
