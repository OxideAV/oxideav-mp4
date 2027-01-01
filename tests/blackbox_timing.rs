//! Live black-box timing matrix, ours → foreign.
//!
//! Synthetic timelines (frame rate × time base × constant / variable
//! frame durations × decode-order reordering × audio track × length ×
//! layout) are laid over real H.264 and AAC packets and written by this
//! crate's muxer. `ffprobe` must then report, for every packet, the
//! presentation time, decode time and duration the packet was handed
//! over with — compared as exact rationals, never as rounded seconds —
//! and, for a constant frame rate, that rate. The file is read back by
//! this crate's demuxer under the same comparison, copied through
//! `ffmpeg -c copy` and read again by both, and a few files are played
//! by `mpv`.
//!
//! Skips when the tools are absent. `OXIDEAV_MP4_TIMING=<substring>`
//! restricts the run, `OXIDEAV_MP4_TIMING_LONG=1` adds the two-hour
//! timelines, `OXIDEAV_MP4_TIMING_KEEP=1` keeps the files and
//! `OXIDEAV_MP4_TIMING_OUT=<file>` receives one line per case.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use oxideav_core::{Demuxer, Muxer, Packet, RuntimeContext, StreamInfo, TimeBase, WriteSeek};
use oxideav_mp4::{FragmentCadence, FragmentedOptions, Mp4MuxerOptions};

fn tool_ok(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The frame rates of the matrix, as `(numerator, denominator)`.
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

/// The clock the packets are stamped in.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Clock {
    /// One tick a frame: `1/24`, `1001/30000`.
    Frame,
    /// Milliseconds: every timestamp rounded to `1/1000`.
    Millis,
    /// `1/90000`, rounded where a frame is not a whole number of ticks.
    Ninety,
    /// `1/30000` with 1001-tick frames; `1/24000` with 1000-tick ones.
    Fine,
}

impl Clock {
    fn name(self) -> &'static str {
        match self {
            Clock::Frame => "tbframe",
            Clock::Millis => "tbms",
            Clock::Ninety => "tb90k",
            Clock::Fine => "tbfine",
        }
    }

    fn time_base(self, (num, den): (i64, i64)) -> TimeBase {
        match self {
            Clock::Frame => TimeBase::new(den, num),
            Clock::Millis => TimeBase::new(1, 1000),
            Clock::Ninety => TimeBase::new(1, 90_000),
            Clock::Fine if den == 1 => TimeBase::new(1, num * 1000),
            Clock::Fine => TimeBase::new(1, num),
        }
    }

    /// The timestamp of the instant `units` frame periods after zero.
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
    Fragmented,
    FragmentedKey,
}

impl Layout {
    fn name(self) -> &'static str {
        match self {
            Layout::Progressive => "prog",
            Layout::Faststart => "fast",
            Layout::Fragmented => "frag",
            Layout::FragmentedKey => "fragkey",
        }
    }

    fn options(self) -> Mp4MuxerOptions {
        let frag = |c| Some(FragmentedOptions::default().with_cadence(c));
        match self {
            Layout::Progressive => Mp4MuxerOptions::default(),
            Layout::Faststart => Mp4MuxerOptions::default().with_faststart(true),
            Layout::Fragmented => {
                Mp4MuxerOptions::default().with_fragmented(frag(FragmentCadence::EverySeconds(1.0)))
            }
            Layout::FragmentedKey => {
                Mp4MuxerOptions::default().with_fragmented(frag(FragmentCadence::EveryKeyframe))
            }
        }
    }
}

#[derive(Clone, Debug)]
struct Case {
    rate: (i64, i64),
    clock: Clock,
    /// Frame durations of 1, 2, 3 or 5 periods instead of 1.
    variable: bool,
    /// Decode order differs from presentation order.
    reordered: bool,
    /// Packets state their duration.
    durations: bool,
    /// Audio sample rate of a second track.
    audio: Option<u32>,
    frames: usize,
    /// The video track starts this many frame periods after zero.
    start: i64,
    layout: Layout,
}

impl Case {
    fn name(&self) -> String {
        format!(
            "r{}_{}_{}_{}{}{}_{}_n{}{}_{}",
            self.rate.0,
            self.rate.1,
            self.clock.name(),
            if self.variable { "vfr" } else { "cfr" },
            if self.reordered { "_b" } else { "_i" },
            if self.durations { "" } else { "_nodur" },
            self.audio.map_or("noaud".to_string(), |r| format!("a{r}")),
            self.frames,
            if self.start != 0 {
                format!("_s{}", self.start)
            } else {
                String::new()
            },
            self.layout.name(),
        )
    }
}

/// A source clip: its stream and packets as this crate's demuxer
/// reports them.
struct Clip {
    stream: StreamInfo,
    packets: Vec<Packet>,
}

fn demux(path: &Path) -> Result<(Vec<StreamInfo>, Vec<Packet>), String> {
    let ctx = RuntimeContext::new();
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut d =
        oxideav_mp4::demux::open_typed(Box::new(file), &ctx.codecs).map_err(|e| e.to_string())?;
    let streams = d.streams().to_vec();
    let mut packets = Vec::new();
    loop {
        match d.next_packet() {
            Ok(p) => packets.push(p),
            Err(e) if e.is_eof() => break,
            Err(e) => return Err(format!("next_packet: {e}")),
        }
    }
    Ok((streams, packets))
}

fn make_clip(dir: &Path, name: &str, args: &str) -> Option<Clip> {
    let path = dir.join(format!("{name}.mp4"));
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-nostdin"])
        .args(args.split_whitespace())
        .arg("-bitexact")
        .arg(&path)
        .output()
        .ok()?;
    if !made.status.success() {
        eprintln!("{name}: {}", String::from_utf8_lossy(&made.stderr));
        return None;
    }
    let (mut streams, packets) = demux(&path).ok()?;
    Some(Clip {
        stream: streams.swap_remove(0),
        packets,
    })
}

/// 24 frames in two closed groups of pictures, at `rate`.
fn video_clip(dir: &Path, rate: (i64, i64), reordered: bool) -> Option<Clip> {
    let bf = if reordered { 2 } else { 0 };
    make_clip(
        dir,
        &format!("v_{}_{}_{bf}", rate.0, rate.1),
        &format!(
            "-f lavfi -i testsrc2=s=32x32:r={}/{} -frames:v 24 -c:v libx264 -preset veryfast \
             -bf {bf} -g 12 -x264-params open-gop=0:scenecut=0:b-pyramid=none",
            rate.0, rate.1
        ),
    )
}

fn audio_clip(dir: &Path, rate: u32) -> Option<Clip> {
    make_clip(
        dir,
        &format!("a_{rate}"),
        &format!("-f lavfi -i sine=f=440:r={rate}:d=1 -c:a aac -b:a 32k"),
    )
}

/// `(pts, dts, duration)` of one packet in its stream's time base.
type Stamp = (i64, i64, Option<i64>);

struct Timeline {
    streams: Vec<StreamInfo>,
    /// Packets in the order they are written.
    packets: Vec<Packet>,
    /// Per stream, the stamps in packet order.
    stamps: Vec<Vec<Stamp>>,
    /// Every video frame lasts exactly one frame period.
    constant: bool,
}

fn build_timeline(case: &Case, video: &Clip, audio: Option<&Clip>) -> Timeline {
    let n = case.frames;
    let period = video.packets.len();
    // Presentation rank of each clip packet within the clip.
    let first = video.packets.iter().filter_map(|p| p.pts).min().unwrap();
    let step = video.packets[0].duration.unwrap().max(1);
    let clip_rank: Vec<i64> = video
        .packets
        .iter()
        .map(|p| (p.pts.unwrap() - first) / step)
        .collect();
    // Presentation rank of each of the `n` packets: by clip order, made
    // gapless (the last period may be cut short).
    let mut order: Vec<usize> = (0..n).collect();
    let key = |k: usize| (k / period) as i64 * period as i64 + clip_rank[k % period];
    order.sort_by_key(|&k| key(k));
    let mut rank = vec![0i64; n];
    for (r, &k) in order.iter().enumerate() {
        rank[k] = r as i64;
    }
    let depth = (0..n).map(|k| k as i64 - rank[k]).max().unwrap_or(0).max(0);
    // Presentation instants in frame periods: `at[j]` for rank `j`,
    // `at[n]` the end.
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
    let mut vstream = video.stream.clone();
    vstream.index = 0;
    vstream.time_base = tb;
    vstream.duration = None;
    vstream.start_time = None;
    let mut vstamps = Vec::with_capacity(n);
    let mut vpackets = Vec::with_capacity(n);
    for (k, &r) in rank.iter().enumerate() {
        let src = &video.packets[k % period];
        let pts = stamp(r);
        let dts = stamp(k as i64 - depth);
        let duration = case.durations.then(|| stamp(r + 1) - pts);
        let mut p = Packet::new(0, tb, src.data.clone());
        p.pts = Some(pts);
        p.dts = Some(dts);
        p.duration = duration;
        p.flags.keyframe = src.flags.keyframe;
        vstamps.push((pts, dts, duration));
        vpackets.push(p);
    }
    // Constant only where the clock holds a frame period exactly: a
    // few frames on a rounded clock can look evenly spaced at another
    // rate.
    let constant = !case.variable && {
        let r = tb.as_rational();
        let d = stamp(1) - stamp(0);
        d * r.num * case.rate.0 == r.den * case.rate.1
    };
    let mut streams = vec![vstream];
    let mut stamps = vec![vstamps];
    let mut packets = vpackets;
    if let (Some(clip), Some(rate)) = (audio, case.audio) {
        let mut astream = clip.stream.clone();
        astream.index = 1;
        astream.duration = None;
        astream.start_time = None;
        let atb = astream.time_base;
        let end = tb.as_rational();
        let end_samples = (i128::from(stamp(n as i64)) * i128::from(end.num) * i128::from(rate)
            / i128::from(end.den)) as i64;
        let frame = clip.packets[1].duration.unwrap();
        let p0 = clip.packets[0].pts.unwrap();
        let count = ((end_samples - p0) / frame).max(3) as usize;
        let body = clip.packets.len() - 2;
        let mut astamps = Vec::with_capacity(count);
        let mut apackets = Vec::with_capacity(count);
        for k in 0..count {
            let src = if k == 0 {
                &clip.packets[0]
            } else {
                &clip.packets[1 + (k - 1) % body]
            };
            let pts = p0 + k as i64 * frame;
            let mut p = Packet::new(1, atb, src.data.clone());
            p.pts = Some(pts);
            p.dts = Some(pts);
            p.duration = Some(frame);
            p.flags = src.flags;
            p.flags.unit_boundary = false;
            astamps.push((pts, pts, Some(frame)));
            apackets.push(p);
        }
        // Interleave by decode time.
        let vr = tb.as_rational();
        let ar = atb.as_rational();
        let mut merged = Vec::with_capacity(packets.len() + apackets.len());
        let mut vi = packets.into_iter().peekable();
        let mut ai = apackets.into_iter().peekable();
        loop {
            let take_video = match (vi.peek(), ai.peek()) {
                (Some(v), Some(a)) => {
                    i128::from(v.dts.unwrap()) * i128::from(vr.num) * i128::from(ar.den)
                        <= i128::from(a.dts.unwrap()) * i128::from(ar.num) * i128::from(vr.den)
                }
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            merged.push(if take_video { vi.next() } else { ai.next() }.unwrap());
        }
        packets = merged;
        streams.push(astream);
        stamps.push(astamps);
    }
    Timeline {
        streams,
        packets,
        stamps,
        constant,
    }
}

fn mux(path: &Path, tl: &Timeline, options: Mp4MuxerOptions) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let ws: Box<dyn WriteSeek> = Box::new(std::io::BufWriter::new(file));
    let mut m: Box<dyn Muxer> = oxideav_mp4::muxer::open_with_options(ws, &tl.streams, options)
        .map_err(|e| format!("open: {e}"))?;
    m.write_header().map_err(|e| format!("header: {e}"))?;
    for p in &tl.packets {
        m.write_packet(p).map_err(|e| format!("packet: {e}"))?;
    }
    m.write_trailer().map_err(|e| format!("trailer: {e}"))
}

/// What a reader reports for one stream.
#[derive(Default, Debug)]
struct Read {
    time_base: (i64, i64),
    r_frame_rate: (i64, i64),
    avg_frame_rate: (i64, i64),
    packets: Vec<Stamp>,
}

fn ratio(text: &str) -> (i64, i64) {
    let (a, b) = text.split_once('/').unwrap_or((text, "1"));
    (a.parse().unwrap_or(0), b.parse().unwrap_or(0))
}

fn ffprobe(path: &Path) -> Result<Vec<Read>, String> {
    let run = |entries: &str, format: &str| {
        Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", entries, "-of", format])
            .arg(path)
            .output()
            .map_err(|e| e.to_string())
    };
    let s = run(
        "stream=index,time_base,r_frame_rate,avg_frame_rate",
        "default=nw=1",
    )?;
    let mut out: Vec<Read> = Vec::new();
    for line in String::from_utf8_lossy(&s.stdout).lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "index" => out.push(Read::default()),
            "time_base" => out.last_mut().unwrap().time_base = ratio(value),
            "r_frame_rate" => out.last_mut().unwrap().r_frame_rate = ratio(value),
            "avg_frame_rate" => out.last_mut().unwrap().avg_frame_rate = ratio(value),
            _ => {}
        }
    }
    let p = run("packet=stream_index,pts,dts,duration", "csv=p=0")?;
    let stderr = String::from_utf8_lossy(&p.stderr);
    if !stderr.trim().is_empty() {
        return Err(format!("reader printed: {}", stderr.trim()));
    }
    for line in String::from_utf8_lossy(&p.stdout).lines() {
        let mut f = line.split(',');
        let (Some(i), Some(pts), Some(dts), Some(dur)) = (f.next(), f.next(), f.next(), f.next())
        else {
            continue;
        };
        let Some(read) = i.parse::<usize>().ok().and_then(|i| out.get_mut(i)) else {
            continue;
        };
        read.packets.push((
            pts.parse().map_err(|_| format!("pts {pts:?}"))?,
            dts.parse().map_err(|_| format!("dts {dts:?}"))?,
            dur.parse().ok(),
        ));
    }
    Ok(out)
}

fn ours(path: &Path) -> Result<Vec<Read>, String> {
    let (streams, packets) = demux(path)?;
    let mut out: Vec<Read> = streams
        .iter()
        .map(|s| {
            let r = s.time_base.as_rational();
            Read {
                time_base: (r.num, r.den),
                ..Read::default()
            }
        })
        .collect();
    for p in packets {
        let (Some(pts), Some(dts)) = (p.pts, p.dts) else {
            return Err("packet without a timestamp".into());
        };
        out[p.stream_index as usize]
            .packets
            .push((pts, dts, p.duration));
    }
    Ok(out)
}

/// `a` ticks of `ta` are `b` ticks of `tb` plus `shift` seconds.
fn same(a: i64, ta: (i64, i64), b: i64, tb: (i64, i64), shift: (i128, i128)) -> bool {
    let (a, b) = (i128::from(a), i128::from(b));
    let (an, ad) = (i128::from(ta.0), i128::from(ta.1));
    let (bn, bd) = (i128::from(tb.0), i128::from(tb.1));
    (a * an * bd - b * bn * ad) * shift.1 == shift.0 * ad * bd
}

/// The time by which a copy moved the whole presentation: a black-box
/// copy of a file that starts after zero may start it at zero.
fn common_shift(tl: &Timeline, got: &[Read]) -> (i128, i128) {
    let (Some(read), Some(want)) = (got.first(), tl.stamps.first()) else {
        return (0, 1);
    };
    let r = tl.streams[0].time_base.as_rational();
    let (Some(g), Some(w)) = (
        read.packets.iter().map(|p| p.0).min(),
        want.iter().map(|p| p.0).min(),
    ) else {
        return (0, 1);
    };
    let (gn, gd) = (i128::from(read.time_base.0), i128::from(read.time_base.1));
    let (wn, wd) = (i128::from(r.num), i128::from(r.den));
    if gd == 0 {
        return (0, 1);
    }
    (i128::from(g) * gn * wd - i128::from(w) * wn * gd, gd * wd)
}

/// Compare what a reader reports with the timeline handed to the
/// muxer; one message per kind of difference.
fn compare(
    who: &str,
    tl: &Timeline,
    case: &Case,
    got: &[Read],
    rates: bool,
    shift: (i128, i128),
) -> Vec<String> {
    let mut issues = Vec::new();
    let zero = (0, 1);
    if got.len() != tl.streams.len() {
        return vec![format!("{who}: {} streams", got.len())];
    }
    for (i, (read, want)) in got.iter().zip(&tl.stamps).enumerate() {
        let r = tl.streams[i].time_base.as_rational();
        let tb = (r.num, r.den);
        if read.packets.len() != want.len() {
            issues.push(format!(
                "{who}: stream {i}: {} packets, want {}",
                read.packets.len(),
                want.len()
            ));
            continue;
        }
        let mut bad = [None; 3];
        for (k, (g, w)) in read.packets.iter().zip(want).enumerate() {
            if bad[0].is_none() && !same(g.0, read.time_base, w.0, tb, shift) {
                bad[0] = Some(k);
            }
            if bad[1].is_none() && !same(g.1, read.time_base, w.1, tb, shift) {
                bad[1] = Some(k);
            }
            // The duration a file can hold is the step to the next
            // decode time: where the packet's own duration is another
            // (variable durations under reordering) there is nothing
            // to compare. The last packet's is its own, or by rule the
            // one before it.
            let step = want.get(k + 1).map(|next| next.1 - w.1);
            let expect = match (w.2, step) {
                (Some(d), Some(s)) if d != s => None,
                (Some(d), _) => Some(d),
                (None, Some(s)) => Some(s),
                (None, None) => (k > 0).then(|| w.1 - want[k - 1].1),
            };
            if let (Some(e), Some(d), None) = (expect, g.2, bad[2])
                && !same(d, read.time_base, e, tb, zero)
            {
                bad[2] = Some(k);
            }
        }
        for (what, k) in ["pts", "dts", "duration"].iter().zip(bad) {
            if let Some(k) = k {
                issues.push(format!(
                    "{who}: stream {i}: {what} of packet {k}: {:?} at {:?}, want {:?} at {:?} plus shift {shift:?}",
                    read.packets[k], read.time_base, want[k], tb
                ));
            }
        }
        if i == 0 && rates && tl.constant && want.len() >= 3 {
            for (what, rate) in [("r", read.r_frame_rate), ("avg", read.avg_frame_rate)] {
                if i128::from(rate.0) * i128::from(case.rate.1)
                    != i128::from(case.rate.0) * i128::from(rate.1)
                {
                    issues.push(format!(
                        "{who}: {what}_frame_rate {}/{}, want {}/{}",
                        rate.0, rate.1, case.rate.0, case.rate.1
                    ));
                }
            }
        }
    }
    issues
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-nostdin", "-i"])
        .arg(from)
        .args(["-map", "0", "-c", "copy", "-bitexact"])
        // Keep the external copy's edit list exact. Its default 1 kHz
        // movie clock rounds a delayed video start (e.g. 1/24 s)
        // independently of AAC priming. This is the least common
        // multiple of the video and audio clocks in this matrix.
        .args(["-movie_timescale", "176400000"])
        .arg(to)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Exit status of the player run over the file.
fn play(path: &Path) -> Option<i32> {
    Command::new("mpv")
        .args(["--no-config", "--really-quiet", "--vo=null", "--ao=null"])
        .args(["--untimed", "--frames=300"])
        .arg(path)
        .output()
        .ok()?
        .status
        .code()
}

fn cases(long: bool) -> Vec<Case> {
    let clocks = [Clock::Frame, Clock::Millis, Clock::Ninety, Clock::Fine];
    let layouts = [
        Layout::Progressive,
        Layout::Faststart,
        Layout::Fragmented,
        Layout::FragmentedKey,
    ];
    let mut out = Vec::new();
    let mut n = 0usize;
    for rate in RATES {
        for clock in clocks {
            for reordered in [false, true] {
                for layout in layouts {
                    // The plain grid: 100 constant frames, the audio
                    // rate rotating through none / 44.1 / 48 kHz.
                    n += 1;
                    let base = Case {
                        rate,
                        clock,
                        variable: false,
                        reordered,
                        durations: true,
                        audio: [None, Some(44_100), Some(48_000)][n % 3],
                        frames: 100,
                        start: 0,
                        layout,
                    };
                    out.push(base.clone());
                    // Variable frame durations; packets without a
                    // duration; the short ends; a delayed start.
                    out.push(Case {
                        variable: true,
                        audio: [Some(48_000), None, Some(44_100)][n % 3],
                        frames: 61,
                        ..base.clone()
                    });
                    out.push(Case {
                        durations: false,
                        variable: n.is_multiple_of(2),
                        frames: 37,
                        ..base.clone()
                    });
                    out.push(Case {
                        frames: [1, 2, 3, 5][n % 4],
                        ..base.clone()
                    });
                    out.push(Case {
                        start: [7, 1, 30][n % 3],
                        frames: 40,
                        ..base.clone()
                    });
                }
            }
        }
    }
    // A minute and (on request) two hours.
    let lengths: &[(i64, &str)] = if long {
        &[(60, "minute"), (7200, "hours")]
    } else {
        &[(60, "minute")]
    };
    for &(seconds, _) in lengths {
        for (k, rate) in RATES.into_iter().enumerate() {
            if seconds > 60 && ![0, 1, 3, 8, 9].contains(&k) {
                continue;
            }
            for layout in [Layout::Progressive, Layout::Faststart, Layout::Fragmented] {
                n += 1;
                out.push(Case {
                    rate,
                    clock: clocks[(k + n) % 4],
                    variable: false,
                    reordered: n.is_multiple_of(2),
                    durations: true,
                    audio: Some([44_100, 48_000][n % 2]),
                    frames: (seconds * rate.0 / rate.1) as usize,
                    start: 0,
                    layout,
                });
            }
        }
    }
    out
}

struct Clips {
    video: Vec<((i64, i64), bool, Clip)>,
    audio: Vec<(u32, Clip)>,
}

fn run_case(dir: &Path, case: &Case, clips: &Clips, serial: usize) -> Vec<String> {
    let name = case.name();
    let video = clips
        .video
        .iter()
        .find(|(r, b, _)| *r == case.rate && *b == case.reordered)
        .map(|(_, _, c)| c)
        .unwrap();
    let audio = case
        .audio
        .and_then(|r| clips.audio.iter().find(|(rate, _)| *rate == r))
        .map(|(_, c)| c);
    let tl = build_timeline(case, video, audio);
    let path = dir.join(format!("{name}.mp4"));
    let copied = dir.join(format!("{name}.copy.mp4"));
    let mut issues = Vec::new();
    match mux(&path, &tl, case.layout.options()) {
        Err(e) => issues.push(format!("mux: {e}")),
        Ok(()) => {
            match ffprobe(&path) {
                Ok(got) => issues.extend(compare("reader", &tl, case, &got, true, (0, 1))),
                Err(e) => issues.push(format!("reader: {e}")),
            }
            match ours(&path) {
                Ok(got) => issues.extend(compare("self", &tl, case, &got, false, (0, 1))),
                Err(e) => issues.push(format!("self: {e}")),
            }
            // Read on demand or expanded at open, the file must look
            // the same (the longest ones are left to the packet
            // comparison above).
            if case.frames <= 10_000
                && let Err(e) = std::fs::read(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|bytes| common::open_modes_agree(&bytes, 25))
            {
                issues.push(format!("open modes: {e}"));
            }
            // ours → black-box copy → both readers. The copy is held to
            // the timeline too (it may move the whole presentation to
            // start at zero): a copy that moved one timestamp against
            // another was handed a file it could not keep.
            if case.frames <= 10_000 {
                match copy(&path, &copied) {
                    Err(e) => issues.push(format!("copy: {e}")),
                    Ok(()) => {
                        match ffprobe(&copied) {
                            Ok(got) => {
                                let shift = common_shift(&tl, &got);
                                issues.extend(compare("copy-reader", &tl, case, &got, true, shift));
                            }
                            Err(e) => issues.push(format!("copy-reader: {e}")),
                        }
                        match ours(&copied) {
                            Ok(got) => {
                                let shift = common_shift(&tl, &got);
                                issues.extend(compare("copy-self", &tl, case, &got, false, shift));
                            }
                            Err(e) => issues.push(format!("copy-self: {e}")),
                        }
                    }
                }
            }
            if serial.is_multiple_of(97) && tool_ok("mpv") && play(&path) != Some(0) {
                issues.push("player: did not play to the end".into());
            }
        }
    }
    if std::env::var_os("OXIDEAV_MP4_TIMING_KEEP").is_none() {
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&copied);
    }
    issues
}

#[test]
fn timing_matrix() {
    if !tool_ok("ffmpeg") || !tool_ok("ffprobe") {
        eprintln!("timing matrix skipped: ffmpeg / ffprobe not found");
        return;
    }
    let dir: PathBuf =
        std::env::temp_dir().join(format!("oxideav-mp4-timing-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut clips = Clips {
        video: Vec::new(),
        audio: Vec::new(),
    };
    for rate in RATES {
        for reordered in [false, true] {
            let Some(clip) = video_clip(&dir, rate, reordered) else {
                eprintln!("timing matrix skipped: no H.264 encoder");
                return;
            };
            clips.video.push((rate, reordered, clip));
        }
    }
    for rate in [44_100, 48_000] {
        let Some(clip) = audio_clip(&dir, rate) else {
            eprintln!("timing matrix skipped: no AAC encoder");
            return;
        };
        clips.audio.push((rate, clip));
    }
    let filter = std::env::var("OXIDEAV_MP4_TIMING").ok();
    let long = std::env::var_os("OXIDEAV_MP4_TIMING_LONG").is_some();
    let list: Vec<Case> = cases(long)
        .into_iter()
        .filter(|c| {
            filter
                .as_ref()
                .is_none_or(|f| c.name().contains(f.as_str()))
        })
        .collect();
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<(String, Vec<String>)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(case) = list.get(i) else {
                        break;
                    };
                    let issues = run_case(&dir, case, &clips, i);
                    results.lock().unwrap().push((case.name(), issues));
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort();
    let failed: Vec<&(String, Vec<String>)> =
        results.iter().filter(|(_, i)| !i.is_empty()).collect();
    if let Ok(out) = std::env::var("OXIDEAV_MP4_TIMING_OUT") {
        let mut text = String::new();
        for (name, issues) in &results {
            text.push_str(&format!(
                "{name}\t{}\t{}\n",
                if issues.is_empty() { "ok" } else { "FAIL" },
                issues.join(" | ")
            ));
        }
        let _ = std::fs::write(out, text);
    }
    if std::env::var_os("OXIDEAV_MP4_TIMING_KEEP").is_none() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    eprintln!(
        "timing matrix: {} cases, {} exact, {} not",
        results.len(),
        results.len() - failed.len(),
        failed.len()
    );
    for (name, issues) in failed.iter().take(40) {
        eprintln!("  {name}: {}", issues.join(" | "));
    }
    assert!(failed.is_empty(), "{} timing cases differ", failed.len());
}
