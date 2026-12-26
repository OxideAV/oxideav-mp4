//! Movie fragments read as they arrive ([`FragmentDemuxer`]): an init
//! segment and media segments, or a fragmented file, fed whole, in
//! chunks cut anywhere, through a reader that cannot seek, and through
//! the registry's `dash` demuxer.
//!
//! The fixtures (`tests/fixtures/streaming/gen.sh`) are written by
//! black-box `ffmpeg`; each `*.packets` file beside them is what
//! `ffprobe -show_packets` reports. Every way of reading must give the
//! packets the seekable demuxer gives — payload, pts, dts, duration,
//! keyframe and discard flags, stream index, in the same order — and
//! both must agree with ffprobe's list.

use std::io::{Cursor, Read, Seek, SeekFrom};

use oxideav_core::{Demuxer, Error, NullCodecResolver, Packet, RuntimeContext, StreamInfo};
use oxideav_mp4::{FragmentDemuxer, FragmentEvent};

fn fixture(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/tests/fixtures/streaming/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    b << 16 | a
}

/// A packet as one line of `ffprobe -show_packets -of csv`:
/// `stream_index,pts,dts,duration,size,flags,data_hash`.
fn line(p: &Packet) -> String {
    format!(
        "{},{},{},{},{},{}{}_,adler32:{:08x}",
        p.stream_index,
        p.pts.unwrap(),
        p.dts.unwrap(),
        p.duration.unwrap(),
        p.data.len(),
        if p.flags.keyframe { 'K' } else { '_' },
        if p.flags.discard { 'D' } else { '_' },
        adler32(&p.data),
    )
}

fn lines(packets: &[Packet]) -> Vec<String> {
    packets.iter().map(line).collect()
}

/// Every packet of the seekable demuxer.
fn seekable(bytes: &[u8]) -> (Vec<StreamInfo>, Vec<Packet>) {
    let mut d =
        oxideav_mp4::demux::open_typed(Box::new(Cursor::new(bytes.to_vec())), &NullCodecResolver)
            .expect("seekable open");
    let streams = d.streams().to_vec();
    let mut out = Vec::new();
    loop {
        match d.next_packet() {
            Ok(p) => out.push(p),
            Err(Error::Eof) => break,
            Err(e) => panic!("seekable: {e}"),
        }
    }
    (streams, out)
}

/// Read out what has been pushed.
fn drain(d: &mut FragmentDemuxer, out: &mut Vec<Packet>) {
    while let Some(p) = d.poll_packet().expect("poll_packet") {
        out.push(p);
    }
}

/// Read to the end (after `end()`).
fn finish(d: &mut FragmentDemuxer, out: &mut Vec<Packet>) {
    loop {
        match d.poll_packet() {
            Ok(Some(p)) => out.push(p),
            Ok(None) => panic!("ended demuxer asks for more"),
            Err(Error::Eof) => break,
            Err(e) => panic!("poll_packet: {e}"),
        }
    }
}

/// The bytes of one resource, pushed `chunk` at a time.
fn pushed(bytes: &[u8], chunk: usize) -> (FragmentDemuxer, Vec<Packet>) {
    let mut d = FragmentDemuxer::new();
    let mut out = Vec::new();
    for part in bytes.chunks(chunk) {
        d.push(part).unwrap();
        drain(&mut d, &mut out);
        // Nothing is kept beyond what cannot be used yet: at most the
        // part just pushed and what an unfinished box or sample holds
        // back.
        assert!(d.buffered_bytes() <= bytes.len());
    }
    d.end();
    finish(&mut d, &mut out);
    assert_eq!(d.buffered_bytes(), 0, "bytes left behind at the end");
    assert_eq!(d.truncations(), 0);
    (d, out)
}

/// A reader that gives a few bytes at a time and cannot seek.
struct Trickle {
    data: Cursor<Vec<u8>>,
    step: usize,
}

impl Read for Trickle {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.step);
        self.data.read(&mut buf[..n])
    }
}

impl Seek for Trickle {
    fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
        Err(std::io::Error::other("this input cannot seek"))
    }
}

fn trickle(bytes: &[u8], step: usize) -> Trickle {
    Trickle {
        data: Cursor::new(bytes.to_vec()),
        step,
    }
}

fn through_trait(mut d: Box<dyn Demuxer>) -> Vec<Packet> {
    let mut out = Vec::new();
    loop {
        match d.next_packet() {
            Ok(p) => out.push(p),
            Err(Error::Eof) => break,
            Err(e) => panic!("next_packet: {e}"),
        }
    }
    out
}

/// What the two demuxers must agree on about a stream: everything but
/// what only a complete file states.
fn stream_brief(s: &StreamInfo) -> String {
    let mut p = s.params.clone();
    p.frame_rate = None;
    // The trim counts need every sample's duration: the forward-only
    // reader leaves them unspecified, in the record as in the options.
    p.gapless = Default::default();
    let mut kept = oxideav_core::CodecOptions::new();
    for (k, v) in p.options.iter().filter(|(k, _)| !k.starts_with("gapless_")) {
        kept.insert(k, v);
    }
    p.options = kept;
    format!("{} {:?} {:?}", s.index, s.time_base, p)
}

fn same_streams(a: &[StreamInfo], b: &[StreamInfo], what: &str) {
    assert_eq!(a.len(), b.len(), "{what}: stream count");
    for (x, y) in a.iter().zip(b) {
        assert_eq!(stream_brief(x), stream_brief(y), "{what}");
    }
}

/// ffprobe's list, per stream (it interleaves the streams by time,
/// the demuxers by file position).
fn per_stream(all: &[String], streams: usize) -> Vec<Vec<String>> {
    let mut out = vec![Vec::new(); streams];
    for l in all {
        let i: usize = l.split(',').next().unwrap().parse().unwrap();
        out[i].push(l.clone());
    }
    out
}

/// ffprobe's packets: the seven fields of [`line`] (any side data it
/// lists after them is left out).
fn expected(name: &str) -> Vec<String> {
    String::from_utf8(fixture(name))
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.split(',').take(7).collect::<Vec<_>>().join(","))
        .collect()
}

/// Our packets as ffprobe lists them. It has no flag for a packet the
/// edit list leaves out of the presentation (it names the samples to
/// skip in side data instead), so that flag is cleared; and
/// `video_pts_shift` is added to stream 0's pts, for the one file whose
/// video it reports later than the file's own offsets place it.
fn as_ffprobe(packets: &[Packet], video_pts_shift: i64) -> Vec<String> {
    packets
        .iter()
        .map(|p| {
            let mut p = p.clone();
            p.flags.discard = false;
            if p.stream_index == 0 {
                p.pts = p.pts.map(|t| t + video_pts_shift);
            }
            line(&p)
        })
        .collect()
}

/// One resource, every way of reading it.
fn check_file(file: &str, packets: &str) {
    check_file_shifted(file, packets, 0)
}

fn check_file_shifted(file: &str, packets: &str, video_pts_shift: i64) {
    let bytes = fixture(file);
    let (streams, want) = seekable(&bytes);
    assert!(!want.is_empty(), "{file}: no packets");
    let want_lines = lines(&want);

    // ffprobe.
    let theirs = expected(packets);
    assert_eq!(
        per_stream(&as_ffprobe(&want, video_pts_shift), streams.len()),
        per_stream(&theirs, streams.len()),
        "{file}: seekable demuxer against ffprobe"
    );

    // Pushed whole, and in chunks cut anywhere.
    for chunk in [bytes.len(), 1, 2, 7, 61, 1000] {
        let (d, got) = pushed(&bytes, chunk);
        assert_eq!(lines(&got), want_lines, "{file}: pushed {chunk} at a time");
        for (g, w) in got.iter().zip(&want) {
            assert_eq!(g.data, w.data);
            assert_eq!(g.time_base, w.time_base);
        }
        same_streams(d.streams(), &streams, file);
    }

    // A reader that cannot seek, a few bytes a read.
    for step in [3, 4096] {
        let d = FragmentDemuxer::from_reader(Box::new(trickle(&bytes, step)), &NullCodecResolver)
            .expect("from_reader");
        same_streams(d.streams(), &streams, file);
        let got = through_trait(Box::new(d));
        assert_eq!(lines(&got), want_lines, "{file}: reader, {step} a read");
    }

    // The registry's forward-only demuxer.
    let ctx = {
        let mut ctx = RuntimeContext::new();
        oxideav_mp4::register(&mut ctx);
        ctx
    };
    for name in ["dash", "cmaf"] {
        let d = ctx
            .containers
            .open_demuxer(name, Box::new(trickle(&bytes, 17)), &ctx.codecs)
            .expect("registry open");
        assert_eq!(d.format_name(), "mp4");
        let got = through_trait(d);
        assert_eq!(lines(&got), want_lines, "{file}: registry {name}");
    }
}

#[test]
fn cmaf_h264_aac() {
    check_file("cmaf-h264-aac.mp4", "cmaf-h264-aac.packets");
}

/// Version-1 runs with signed composition offsets (`trun`, §8.8.8):
/// the file places its first picture at 0 and a later one before its
/// decode time. ffprobe lists the same packets with every pts 512
/// later, which keeps pts at or after dts; the offsets as written are
/// what the seekable demuxer reports and what is checked here.
#[test]
fn negative_composition_offsets() {
    check_file_shifted("negative-cts-h264.mp4", "negative-cts-h264.packets", 512);
    let (_, packets) = seekable(&fixture("negative-cts-h264.mp4"));
    assert!(packets.iter().any(|p| p.pts < p.dts));
    assert_eq!(packets.iter().map(|p| p.pts.unwrap()).min(), Some(0));
}

#[test]
fn absolute_base_data_offset() {
    check_file("abs-h264-aac.mp4", "abs-h264-aac.packets");
}

#[test]
fn samples_in_the_moov_then_fragments() {
    check_file("moov-samples-h264-aac.mp4", "moov-samples-h264-aac.packets");
}

#[test]
fn hevc_with_sidx() {
    check_file("hevc.mp4", "hevc.packets");
}

#[test]
fn opus() {
    check_file("opus.mp4", "opus.packets");
}

/// The fixtures other tests already hold: two track fragments with an
/// inherited base, and Smooth Streaming.
#[test]
fn other_fragmented_fixtures() {
    for name in ["frag-inherited-base.mp4", "smooth.ismv"] {
        let path = format!(
            "{}/tests/fixtures/blackbox/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let bytes = std::fs::read(path).unwrap();
        let (streams, want) = seekable(&bytes);
        assert!(!want.is_empty());
        for chunk in [bytes.len(), 1, 13] {
            let (d, got) = pushed(&bytes, chunk);
            assert_eq!(lines(&got), lines(&want), "{name}: {chunk}");
            same_streams(d.streams(), &streams, name);
        }
    }
}

/// The DASH renditions: `(init, media segments)`.
fn rendition(r: usize) -> (Vec<u8>, Vec<Vec<u8>>) {
    let init = fixture(&format!("dash-{r}-init.m4s"));
    let mut segments = Vec::new();
    for n in 1.. {
        let path = format!(
            "{}/tests/fixtures/streaming/dash-{r}-{n}.m4s",
            env!("CARGO_MANIFEST_DIR")
        );
        match std::fs::read(path) {
            Ok(b) => segments.push(b),
            Err(_) => break,
        }
    }
    assert!(segments.len() >= 3);
    (init, segments)
}

fn joined(init: &[u8], segments: &[Vec<u8>]) -> Vec<u8> {
    let mut all = init.to_vec();
    for s in segments {
        all.extend_from_slice(s);
    }
    all
}

/// An init segment, then media segments one at a time: each rendition
/// (two of video, one of audio — single-track presentations with an
/// init segment each) gives the packets the seekable demuxer reads
/// from `init ++ segments`, which are ffprobe's.
#[test]
fn init_segment_then_media_segments() {
    for r in 0..3 {
        let (init, segments) = rendition(r);
        let (streams, want) = seekable(&joined(&init, &segments));
        let want_lines = lines(&want);
        assert_eq!(
            as_ffprobe(&want, 0),
            expected(&format!("dash-{r}.packets")),
            "rendition {r}"
        );

        let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
        assert_eq!(d.stream_params_generation(), 1);
        same_streams(d.streams(), &streams, "init segment");
        // Nothing to read before a segment is pushed, and no event for
        // the init segment the constructor took.
        assert!(d.poll_event().unwrap().is_none());
        let mut got = Vec::new();
        let mut per_segment = Vec::new();
        for s in &segments {
            d.push_segment(s).unwrap();
            let before = got.len();
            drain(&mut d, &mut got);
            per_segment.push(got.len() - before);
            // A segment is let go once its packets are out.
            assert_eq!(d.buffered_bytes(), 0);
        }
        assert!(per_segment.iter().all(|&n| n > 0), "{per_segment:?}");
        // Not the end until the caller says so.
        assert!(d.poll_packet().unwrap().is_none());
        assert!(matches!(Demuxer::next_packet(&mut d), Err(Error::NeedMore)));
        d.end();
        assert!(matches!(d.poll_packet(), Err(Error::Eof)));
        assert!(matches!(Demuxer::next_packet(&mut d), Err(Error::Eof)));
        assert_eq!(lines(&got), want_lines, "rendition {r}");
        assert_eq!(d.truncations(), 0);

        // The same with every segment pushed ahead, then cut anywhere.
        let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
        for s in &segments {
            d.push_segment(s).unwrap();
        }
        d.end();
        let mut got = Vec::new();
        finish(&mut d, &mut got);
        assert_eq!(lines(&got), want_lines);

        let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
        let mut got = Vec::new();
        for s in &segments {
            let (head, tail) = s.split_at(s.len() / 3);
            d.push_segment(head).unwrap();
            drain(&mut d, &mut got);
            for part in tail.chunks(5) {
                d.push(part).unwrap();
                drain(&mut d, &mut got);
            }
        }
        assert_eq!(lines(&got), want_lines);
    }
}

/// What a segment says before its packets are read: `segment_info` on
/// bytes not yet pushed, and the `Fragment` event ahead of the packets.
#[test]
fn segment_times_before_its_packets() {
    let (init, segments) = rendition(0);
    let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
    let mut next_start = 0i64;
    for s in &segments {
        let info = d.segment_info(s).unwrap();
        assert!(!info.is_empty());
        let first = &info[0].tracks[0];
        assert!(first.decode_time_stated);
        assert!(first.starts_with_sync);
        assert_eq!(first.first_decode_time, next_start);
        let (from, to) = info[0].span_micros().unwrap();
        assert!(to > from);

        d.push_segment(s).unwrap();
        // The event comes first and says the same.
        let mut events = Vec::new();
        while let Some(e) = d.poll_event().unwrap() {
            events.push(e);
        }
        // The segment's sidx, then the fragment, then its packets.
        assert!(
            matches!(events[0], FragmentEvent::Sidx(_)),
            "{:?}",
            events[0]
        );
        let FragmentEvent::Fragment(f) = &events[1] else {
            panic!("second event of a segment: {:?}", events[1]);
        };
        assert!(matches!(events[2], FragmentEvent::Packet(_)));
        assert_eq!(f.sequence_number, info[0].sequence_number);
        assert_eq!(f.tracks[0].first_decode_time, first.first_decode_time);
        assert_eq!(f.tracks[0].duration, first.duration);
        assert_eq!(f.tracks[0].sample_count, first.sample_count);
        // Its packets follow: as many as it said, lasting as long.
        let mut count = 0u32;
        let mut total = 0i64;
        let mut earliest = i64::MAX;
        let fragments = events
            .iter()
            .filter(|e| matches!(e, FragmentEvent::Fragment(_)))
            .count();
        for e in &events {
            if let FragmentEvent::Packet(p) = e {
                count += 1;
                total += p.duration.unwrap();
                earliest = earliest.min(p.pts.unwrap());
            }
        }
        let said: u32 = info.iter().map(|f| f.tracks[0].sample_count).sum();
        let lasting: i64 = info.iter().map(|f| f.tracks[0].duration).sum();
        assert_eq!(fragments, info.len());
        assert_eq!(count, said);
        assert_eq!(total, lasting);
        assert_eq!(earliest, first.earliest_presentation_time);
        next_start = first.first_decode_time + lasting;
    }
}

/// A switch to another rendition: its init segment, then its segments.
/// The change of streams is told between the last packet of the old
/// streams and the first of the new, and only when the init segment
/// differs.
#[test]
fn rendition_switch_with_a_new_init_segment() {
    let (init_a, seg_a) = rendition(0);
    let (init_b, seg_b) = rendition(1);
    let (_, want_a) = seekable(&joined(&init_a, &seg_a));
    let (streams_b, want_b) = seekable(&joined(&init_b, &seg_b));

    let mut d = FragmentDemuxer::from_init(&init_a, &NullCodecResolver).unwrap();
    assert_eq!(d.streams()[0].params.width, Some(32));
    d.push_segment(&seg_a[0]).unwrap();
    // The same init segment again is no change.
    d.set_init(&init_a, &NullCodecResolver).unwrap();
    d.push_segment(&seg_a[1]).unwrap();
    // Pushed ahead of the packets before it: it takes effect in order.
    d.set_init(&init_b, &NullCodecResolver).unwrap();
    d.push_segment(&seg_b[2]).unwrap();
    d.end();

    let mut order = Vec::new();
    let mut packets = Vec::new();
    loop {
        match d.poll_event() {
            Ok(Some(FragmentEvent::Packet(p))) => {
                order.push(format!("packet {}x", d.streams()[0].params.width.unwrap()));
                packets.push(p);
            }
            Ok(Some(FragmentEvent::StreamParams { generation })) => {
                assert_eq!(generation, d.stream_params_generation());
                order.push(format!("streams {generation}"));
            }
            Ok(Some(_)) => {}
            Ok(None) => panic!("ended"),
            Err(Error::Eof) => break,
            Err(e) => panic!("{e}"),
        }
    }
    let a_count = lines(&want_a)
        .iter()
        .filter(|l| lines(&packets).contains(l))
        .count();
    let changes: Vec<usize> = order
        .iter()
        .enumerate()
        .filter(|(_, o)| o.starts_with("streams"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(changes.len(), 1, "{order:?}");
    assert_eq!(order[changes[0]], "streams 2");
    assert!(order[..changes[0]].iter().all(|o| o == "packet 32x"));
    assert!(order[changes[0] + 1..].iter().all(|o| o == "packet 48x"));
    assert!(a_count > 0);
    same_streams(d.streams(), &streams_b, "after the switch");

    // The packets: segments 1 and 2 of the first rendition, then
    // segment 3 of the second, with the timestamps each has in its own
    // rendition (one timeline).
    let n01 = seg_a[..2]
        .iter()
        .map(|s| {
            let d = FragmentDemuxer::from_init(&init_a, &NullCodecResolver).unwrap();
            d.segment_info(s)
                .unwrap()
                .iter()
                .map(|f| f.tracks[0].sample_count as usize)
                .sum::<usize>()
        })
        .sum::<usize>();
    assert_eq!(lines(&packets[..n01]), lines(&want_a[..n01]));
    let tail = packets.len() - n01;
    assert_eq!(
        lines(&packets[n01..]),
        lines(&want_b[want_b.len() - tail..])
    );
    assert!(packets[n01].flags.keyframe);
}

/// An init segment that arrives in the stream itself (renditions
/// spliced into one input): the streams change there, with nobody
/// calling `set_init`.
#[test]
fn rendition_switch_in_band() {
    let (init_a, seg_a) = rendition(0);
    let (init_b, seg_b) = rendition(1);
    let mut all = joined(&init_a, &seg_a[..1]);
    // A repeat of the init segment in force changes nothing.
    all.extend_from_slice(&init_a);
    all.extend_from_slice(&seg_a[1]);
    let switch_at = all.len();
    all.extend_from_slice(&init_b);
    all.extend_from_slice(&seg_b[2]);

    let mut d =
        FragmentDemuxer::from_reader(Box::new(trickle(&all, 11)), &NullCodecResolver).unwrap();
    assert_eq!(d.stream_params_generation(), 1);
    let mut widths = Vec::new();
    let mut generations = Vec::new();
    loop {
        match Demuxer::next_packet(&mut d) {
            Ok(_) => {
                widths.push(d.streams()[0].params.width.unwrap());
                generations.push(d.stream_params_generation());
            }
            Err(Error::Eof) => break,
            Err(e) => panic!("{e}"),
        }
    }
    let first_new = generations.iter().position(|&g| g == 2).expect("a switch");
    assert!(first_new > 0);
    assert!(generations[..first_new].iter().all(|&g| g == 1));
    assert!(generations[first_new..].iter().all(|&g| g == 2));
    assert!(widths[..first_new].iter().all(|&w| w == 32));
    assert!(widths[first_new..].iter().all(|&w| w == 48));
    assert!(switch_at > 0);
}

/// Rename every `tfdt` so the fragments state no decode time (a box
/// of an unknown type is stepped over).
fn without_tfdt(segment: &[u8]) -> Vec<u8> {
    let mut out = segment.to_vec();
    let mut i = 0;
    let mut n = 0;
    while i + 4 <= out.len() {
        if &out[i..i + 4] == b"tfdt" {
            out[i..i + 4].copy_from_slice(b"xfdt");
            n += 1;
        }
        i += 1;
    }
    assert!(n > 0);
    out
}

/// Fragments without `tfdt` continue from the one before; after
/// `discontinuity()` (a seek) they do not.
#[test]
fn discontinuity_resets_carried_decode_times() {
    let (init, segments) = rendition(2);
    let bare: Vec<Vec<u8>> = segments.iter().map(|s| without_tfdt(s)).collect();
    let (_, want) = seekable(&joined(&init, &segments));

    // In sequence: the same times as with tfdt (the audio starts at 0).
    let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
    let mut got = Vec::new();
    for s in &bare {
        d.push_segment(s).unwrap();
        drain(&mut d, &mut got);
    }
    assert_eq!(lines(&got), lines(&want));
    assert!(!d.fragment().unwrap().tracks[0].decode_time_stated);

    // A jump: segment 1, then segment 3.
    let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
    let mut first = Vec::new();
    d.push_segment(&bare[0]).unwrap();
    drain(&mut d, &mut first);
    let carried = first.last().unwrap().dts.unwrap() + first.last().unwrap().duration.unwrap();
    d.discontinuity();
    let mut after = Vec::new();
    d.push_segment(&bare[2]).unwrap();
    drain(&mut d, &mut after);
    assert!(carried > 0);
    // Timed as the first fragment of the track was: from media time 0
    // (which the edit list places before the presentation's start).
    assert_eq!(
        after[0].dts, want[0].dts,
        "not timed from the previous segment's end"
    );
    assert_eq!(after[0].pts, want[0].pts);

    // With tfdt the jump lands where the segment says, discontinuity
    // or not.
    let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
    d.push_segment(&segments[0]).unwrap();
    d.discontinuity();
    d.push_segment(&segments[2]).unwrap();
    let mut all = Vec::new();
    drain(&mut d, &mut all);
    let n3 = after.len();
    let skipped = d.segment_info(&segments[1]).unwrap()[0].tracks[0].sample_count as usize;
    let from = first.len() + skipped;
    assert_eq!(lines(&all[..first.len()]), lines(&want[..first.len()]));
    assert_eq!(lines(&all[first.len()..]), lines(&want[from..from + n3]));
}

/// `flush()` drops what was pushed and not read (a seek while segments
/// were held ahead); the streams stay.
#[test]
fn flush_drops_what_is_held() {
    let (init, segments) = rendition(0);
    let (_, want) = seekable(&joined(&init, &segments));
    let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
    d.push_segment(&segments[0]).unwrap();
    d.push_segment(&segments[1]).unwrap();
    let first = d.poll_packet().unwrap().unwrap();
    assert_eq!(line(&first), line(&want[0]));
    assert!(d.buffered_bytes() > 0);
    d.flush();
    assert_eq!(d.buffered_bytes(), 0);
    assert!(d.poll_event().unwrap().is_none());
    d.push_segment(&segments[2]).unwrap();
    let mut got = Vec::new();
    drain(&mut d, &mut got);
    assert_eq!(lines(&got), lines(&want[want.len() - got.len()..]));
    assert_eq!(d.streams().len(), 1);
    assert_eq!(d.stream_params_generation(), 1);
}

/// Fragments that address their data by absolute offset need the
/// segment's place in its resource: given, they read; not given, the
/// fragment is refused rather than read from the wrong bytes.
#[test]
fn absolute_offsets_need_the_segment_position() {
    let bytes = fixture("abs-h264-aac.mp4");
    let (_, want) = seekable(&bytes);
    // Split at the first moof: the init segment, and the rest.
    let cut = bytes.windows(4).position(|w| w == b"moof").unwrap() - 4;
    let (init, media) = bytes.split_at(cut);

    let mut d = FragmentDemuxer::from_init(init, &NullCodecResolver).unwrap();
    d.push_segment_at(cut as u64, media).unwrap();
    d.end();
    let mut got = Vec::new();
    finish(&mut d, &mut got);
    assert_eq!(lines(&got), lines(&want));

    let mut d = FragmentDemuxer::from_init(init, &NullCodecResolver).unwrap();
    d.push_segment(media).unwrap();
    d.end();
    let mut errors = 0;
    let mut packets = 0;
    loop {
        match d.poll_packet() {
            Ok(Some(_)) => packets += 1,
            Ok(None) => panic!("ended"),
            Err(Error::Eof) => break,
            Err(Error::Unsupported(m)) => {
                assert!(m.contains("base_data_offset"), "{m}");
                errors += 1;
            }
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(packets, 0);
    assert!(errors > 0);
}

/// An input that stops anywhere: the packets read are the first ones
/// of the whole input, then `Eof` — at every length.
#[test]
fn truncated_at_every_length() {
    for file in ["cmaf-h264-aac.mp4", "moov-samples-h264-aac.mp4", "hevc.mp4"] {
        let bytes = fixture(file);
        let (_, want) = seekable(&bytes);
        let want = lines(&want);
        let mut most = 0;
        for len in 0..bytes.len() {
            let mut d = FragmentDemuxer::new();
            d.push(&bytes[..len]).unwrap();
            d.end();
            let mut got = Vec::new();
            loop {
                match d.poll_packet() {
                    Ok(Some(p)) => got.push(p),
                    Ok(None) => panic!("{file} cut at {len}: ended demuxer asks for more"),
                    Err(Error::Eof) => break,
                    Err(e) => panic!("{file} cut at {len}: {e}"),
                }
            }
            assert!(got.len() <= want.len());
            assert_eq!(lines(&got), want[..got.len()], "{file} cut at {len}");
            assert!(
                got.len() >= most,
                "{file} cut at {len}: fewer packets than a shorter cut"
            );
            most = got.len();
            assert!(matches!(d.poll_packet(), Err(Error::Eof)));
            // The reader form: the same, as an open error before the
            // moov is whole.
            match FragmentDemuxer::from_reader(
                Box::new(trickle(&bytes[..len], 64)),
                &NullCodecResolver,
            ) {
                Ok(r) => assert_eq!(lines(&through_trait(Box::new(r))), lines(&got)),
                Err(e) => {
                    assert!(got.is_empty());
                    assert!(e.to_string().contains("missing moov"), "{e}");
                }
            }
        }
        // All of them once the last sample is whole (boxes may follow
        // it), all but the last before that.
        assert!(most >= want.len() - 1, "{file}: {most} of {}", want.len());
    }
}

/// A media segment that stops short: the next `push_segment` starts
/// clean, and the cut one is counted.
#[test]
fn truncated_segment_then_the_next() {
    let (init, segments) = rendition(0);
    let (_, want) = seekable(&joined(&init, &segments));
    let whole = |s: &[u8]| {
        let d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
        d.segment_info(s).unwrap()[0].tracks[0].sample_count as usize
    };
    let (n1, n3) = (whole(&segments[0]), whole(&segments[2]));
    for cut in [5, 40, segments[1].len() - 3] {
        let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
        let mut got = Vec::new();
        d.push_segment(&segments[0]).unwrap();
        d.push_segment(&segments[1][..cut]).unwrap();
        d.push_segment(&segments[2]).unwrap();
        drain(&mut d, &mut got);
        assert_eq!(d.truncations(), 1, "cut at {cut}");
        assert_eq!(lines(&got[..n1]), lines(&want[..n1]));
        assert_eq!(
            lines(&got[got.len() - n3..]),
            lines(&want[want.len() - n3..]),
            "cut at {cut}"
        );
        assert!(got.len() < want.len());
        assert_eq!(d.buffered_bytes(), 0);
    }
}

fn boxed(fourcc: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(fourcc);
    out.extend_from_slice(body);
    out
}

/// Sizes the input cannot back: nothing is allocated for them, and
/// the demuxer says so instead of waiting for bytes that never come.
#[test]
fn hostile_sizes() {
    let (init, segments) = rendition(0);

    // A moof that claims 3 GiB.
    let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
    let mut forged = 0xC000_0000u32.to_be_bytes().to_vec();
    forged.extend_from_slice(b"moof");
    forged.extend_from_slice(&[0; 64]);
    d.push_segment(&forged).unwrap();
    assert!(matches!(d.poll_packet(), Err(Error::InvalidData(_))));
    // Nothing more to be had from this segment; the next one reads.
    assert!(d.poll_packet().unwrap().is_none());
    assert_eq!(d.buffered_bytes(), 0);
    d.push_segment(&segments[0]).unwrap();
    assert!(d.poll_packet().unwrap().is_some());

    // A box header that is not one.
    let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
    d.push_segment(&[0, 0, 0, 3, b'm', b'o', b'o', b'f', 1, 2, 3])
        .unwrap();
    assert!(matches!(d.poll_packet(), Err(Error::InvalidData(_))));
    d.end();
    assert!(matches!(d.poll_packet(), Err(Error::Eof)));

    // A run of four thousand million samples, a byte of input for none
    // of them (every field left to the defaults).
    let tfhd = boxed(b"tfhd", &[0, 2, 0, 0, 0, 0, 0, 1]);
    let trun = boxed(b"trun", &[0, 0, 0, 0, 0xEE, 0xFF, 0xFF, 0xFF]);
    let traf = boxed(b"traf", &[tfhd, trun].concat());
    let mfhd = boxed(b"mfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
    let moof = boxed(b"moof", &[mfhd, traf].concat());
    let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
    d.push_segment(&moof).unwrap();
    assert!(matches!(d.poll_packet(), Err(Error::InvalidData(_))));
    assert!(d.poll_packet().unwrap().is_none());

    // A sample that lies gigabytes ahead: dropped, not waited for.
    let tfhd = boxed(b"tfhd", &[0, 2, 0, 0x10, 0, 0, 0, 1, 0, 0, 0, 9]);
    let trun = boxed(b"trun", &[0, 0, 0, 1, 0, 0, 0, 1, 0x7F, 0xFF, 0xFF, 0xF0]);
    let traf = boxed(b"traf", &[tfhd, trun].concat());
    let mfhd = boxed(b"mfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
    let moof = boxed(b"moof", &[mfhd, traf].concat());
    let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
    d.set_max_buffered_bytes(1 << 20);
    d.push_segment(&moof).unwrap();
    assert!(matches!(d.poll_packet(), Err(Error::InvalidData(_))));
    assert!(d.poll_packet().unwrap().is_none());

    // More pushed than may be held.
    let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
    d.set_max_buffered_bytes(100);
    assert!(matches!(
        d.push_segment(&segments[0]),
        Err(Error::ResourceExhausted(_))
    ));

    // A media segment with no init segment before it.
    let mut d = FragmentDemuxer::new();
    d.push(&segments[0]).unwrap();
    assert!(matches!(d.poll_packet(), Err(Error::InvalidData(_))));
    assert!(d.poll_packet().unwrap().is_none());
    let lone = oxideav_mp4::demux::open_streaming(
        Box::new(Cursor::new(segments[0].clone())),
        &NullCodecResolver,
    );
    assert!(lone.is_err());
}

/// `sidx`, `emsg` and `prft` come out as events, in stream order,
/// ahead of the fragment they precede.
#[test]
fn index_and_event_boxes_as_they_come() {
    // The HEVC file has a sidx before each moof.
    let bytes = fixture("hevc.mp4");
    let seekable_sidx = {
        let d = oxideav_mp4::demux::open_typed(
            Box::new(Cursor::new(bytes.clone())),
            &NullCodecResolver,
        )
        .unwrap();
        d.sidxes().to_vec()
    };
    assert!(!seekable_sidx.is_empty());
    let mut d = FragmentDemuxer::new();
    d.push(&bytes).unwrap();
    d.end();
    let mut kinds = Vec::new();
    let mut sidx = Vec::new();
    loop {
        match d.poll_event() {
            Ok(Some(FragmentEvent::Sidx(s))) => {
                kinds.push('s');
                sidx.push(s);
            }
            Ok(Some(FragmentEvent::Fragment(_))) => kinds.push('f'),
            Ok(Some(FragmentEvent::Packet(_))) => kinds.push('p'),
            Ok(Some(FragmentEvent::StreamParams { .. })) => kinds.push('i'),
            Ok(Some(_)) => kinds.push('?'),
            Ok(None) => panic!("ended"),
            Err(Error::Eof) => break,
            Err(e) => panic!("{e}"),
        }
    }
    let kinds: String = kinds.into_iter().collect();
    assert!(kinds.starts_with("isfp"), "{kinds}");
    assert_eq!(sidx.len(), seekable_sidx.len());
    for (a, b) in sidx.iter().zip(&seekable_sidx) {
        assert_eq!(format!("{a:?}"), format!("{b:?}"));
    }

    // An emsg and a prft ahead of the second media segment.
    let (init, segments) = rendition(0);
    let event = oxideav_mp4::emsg::EmsgBox {
        scheme_id_uri: "urn:example:event".into(),
        value: "1".into(),
        timescale: 1000,
        presentation: oxideav_mp4::emsg::EmsgTime::Delta(40),
        event_duration: 80,
        id: 7,
        message_data: b"cue".to_vec(),
    };
    let emsg = oxideav_mp4::emsg::build_emsg_box(&event).unwrap();
    let mut prft = vec![0u8, 0, 0, 0, 0, 0, 0, 1];
    prft.extend_from_slice(&0x1122_3344_5566_7788u64.to_be_bytes());
    prft.extend_from_slice(&512u32.to_be_bytes());
    let prft = boxed(b"prft", &prft);
    let mut d = FragmentDemuxer::from_init(&init, &NullCodecResolver).unwrap();
    d.push_segment(&segments[0]).unwrap();
    d.push_segment(&[emsg, prft, segments[1].clone()].concat())
        .unwrap();
    let mut seen = String::new();
    while let Some(e) = d.poll_event().unwrap() {
        match e {
            FragmentEvent::Emsg(e) => {
                assert_eq!(e, event);
                seen.push('e');
            }
            FragmentEvent::Prft(p) => {
                assert_eq!(p.ntp_timestamp, 0x1122_3344_5566_7788);
                assert_eq!(p.media_time, 512);
                seen.push('r');
            }
            FragmentEvent::Sidx(_) => seen.push('s'),
            FragmentEvent::Fragment(_) => seen.push('f'),
            FragmentEvent::Packet(_) => {
                if !seen.ends_with('p') {
                    seen.push('p');
                }
            }
            _ => seen.push('?'),
        }
    }
    // Segment 1 (sidx, fragment, packets); then the two boxes, and
    // segment 2.
    assert_eq!(seen, "sfpersfp");
}

/// The codec registry names the sample entries of an init segment as
/// it does for the seekable demuxer, and an init segment that arrives
/// later in the stream is named the same way.
#[test]
fn registry_resolves_codecs() {
    let mut ctx = RuntimeContext::new();
    oxideav_mp4::register(&mut ctx);
    for r in 0..3 {
        let (init, segments) = rendition(r);
        let all = joined(&init, &segments);
        let want = oxideav_mp4::demux::open_typed(Box::new(Cursor::new(all)), &ctx.codecs).unwrap();
        let d = FragmentDemuxer::from_init(&init, &ctx.codecs).unwrap();
        same_streams(d.streams(), want.streams(), "registry resolver");
    }
}

/// An input that is still growing: a read that would block is "nothing
/// more yet" (`NeedMore`), not the end; the same call later goes on.
#[test]
fn growing_input_through_the_trait() {
    use std::sync::{Arc, Mutex};

    struct Growing {
        data: Arc<Mutex<(Vec<u8>, bool)>>,
        at: usize,
    }
    impl Read for Growing {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let shared = self.data.lock().unwrap();
            let rest = &shared.0[self.at..];
            if rest.is_empty() {
                return if shared.1 {
                    Ok(0)
                } else {
                    Err(std::io::ErrorKind::WouldBlock.into())
                };
            }
            let n = rest.len().min(buf.len());
            buf[..n].copy_from_slice(&rest[..n]);
            self.at += n;
            Ok(n)
        }
    }

    let (init, segments) = rendition(0);
    let (_, want) = seekable(&joined(&init, &segments));
    let shared = Arc::new(Mutex::new((init.clone(), false)));
    let mut d = FragmentDemuxer::from_reader(
        Box::new(Growing {
            data: shared.clone(),
            at: 0,
        }),
        &NullCodecResolver,
    )
    .unwrap();
    let mut got = Vec::new();
    for (i, s) in segments.iter().enumerate() {
        // Nothing yet: not the end.
        assert!(matches!(Demuxer::next_packet(&mut d), Err(Error::NeedMore)));
        assert!(matches!(Demuxer::next_packet(&mut d), Err(Error::NeedMore)));
        shared.lock().unwrap().0.extend_from_slice(s);
        loop {
            match Demuxer::next_packet(&mut d) {
                Ok(p) => got.push(p),
                Err(Error::NeedMore) => break,
                Err(e) => panic!("segment {i}: {e}"),
            }
        }
        assert!(!got.is_empty());
    }
    shared.lock().unwrap().1 = true;
    assert!(matches!(Demuxer::next_packet(&mut d), Err(Error::Eof)));
    assert_eq!(lines(&got), lines(&want));
}

/// What the reader says about one input, however it is cut: every
/// packet, event and error, in order.
fn transcript(bytes: &[u8], chunk: usize) -> Vec<String> {
    let mut d = FragmentDemuxer::new();
    d.set_max_fragment_samples(10_000);
    let mut log = Vec::new();
    let mut read = |d: &mut FragmentDemuxer, ended: bool| {
        loop {
            assert!(log.len() < 100_000, "runaway read");
            match d.poll_event() {
                Ok(Some(FragmentEvent::Packet(p))) => log.push(line(&p)),
                Ok(Some(e)) => log.push(format!("{e:?}")),
                Ok(None) => {
                    assert!(!ended, "ended demuxer asks for more");
                    break;
                }
                Err(Error::Eof) => {
                    assert!(ended, "end before `end()`");
                    break;
                }
                Err(e) => log.push(format!("error: {e}")),
            }
        }
    };
    for part in bytes.chunks(chunk) {
        d.push(part).unwrap();
        read(&mut d, false);
    }
    d.end();
    read(&mut d, true);
    assert_eq!(d.buffered_bytes(), 0);
    log
}

/// Damaged inputs — bytes flipped, sizes and counts overwritten, the
/// tail cut — never panic, never wait past the end, and read the same
/// whole as cut into pieces.
#[test]
fn damaged_inputs_read_the_same_however_cut() {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let sources: Vec<Vec<u8>> = [
        "cmaf-h264-aac.mp4",
        "abs-h264-aac.mp4",
        "moov-samples-h264-aac.mp4",
        "hevc.mp4",
        "opus.mp4",
    ]
    .iter()
    .map(|f| fixture(f))
    .collect();
    let targets: [&[u8; 4]; 10] = [
        b"moof", b"mdat", b"trun", b"tfhd", b"tfdt", b"traf", b"moov", b"sidx", b"stsz", b"stco",
    ];
    let mut differing = 0;
    for round in 0..1500 {
        let mut m = sources[round % sources.len()].clone();
        for _ in 0..1 + next() % 4 {
            match next() % 4 {
                0 => {
                    let at = next() as usize % m.len();
                    m[at] ^= 1 << (next() % 8);
                }
                1 => {
                    // The size field of a box, or the bytes behind its
                    // type (flags, counts, offsets).
                    let want = targets[next() as usize % targets.len()];
                    let hits: Vec<usize> = (4..m.len().saturating_sub(4))
                        .filter(|&k| &m[k..k + 4] == want.as_slice())
                        .collect();
                    if let Some(&at) = hits.get(next() as usize % hits.len().max(1)) {
                        let from = if next() % 2 == 0 {
                            at - 4
                        } else {
                            at + 4 + 4 * (next() as usize % 4)
                        };
                        for b in m.iter_mut().skip(from).take(4) {
                            *b = next() as u8;
                        }
                    }
                }
                2 => {
                    let cut = next() as usize % (m.len() + 1);
                    m.truncate(cut.max(1));
                }
                _ => {
                    let at = next() as usize % m.len();
                    m[at] = [0, 1, 0xFF, 0x80][next() as usize % 4];
                }
            }
        }
        let whole = transcript(&m, m.len());
        let chunk = 1 + next() as usize % 300;
        let cut = transcript(&m, chunk);
        assert_eq!(whole, cut, "round {round}, {chunk} at a time");
        differing +=
            usize::from(whole != transcript(&sources[round % sources.len()], usize::MAX >> 1));
    }
    assert!(
        differing > 500,
        "the damage did not reach the reader: {differing}"
    );
}
