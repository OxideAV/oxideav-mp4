//! The demuxer reads a regular movie's sample tables on demand rather
//! than expanding them at open. Whatever a caller can observe — the
//! streams, every packet, the sample lists, chapters, where a seek
//! lands and what follows it — must be what the expanded tables give.

mod common;

use std::io::{Cursor, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

use oxideav_core::{CodecId, CodecParameters, Muxer, Packet, StreamInfo, TimeBase, WriteSeek};
use oxideav_mp4::demux::EditListEntry;
use oxideav_mp4::sample_groups::{SampleGroupDescription, SampleToGroup};
use oxideav_mp4::{ChunkPolicy, Mp4MuxerOptions, TrackEditList, TrackSampleGroups};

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

fn video() -> StreamInfo {
    let mut params = CodecParameters::video(CodecId::new("mjpeg"));
    params.width = Some(16);
    params.height = Some(16);
    StreamInfo {
        index: 0,
        time_base: TimeBase::new(1001, 30_000),
        duration: None,
        start_time: None,
        params,
    }
}

fn audio(index: u32) -> StreamInfo {
    let mut params = CodecParameters::audio(CodecId::new("mp3"));
    params.sample_rate = Some(44_100);
    params.channels = Some(2);
    StreamInfo {
        index,
        time_base: TimeBase::new(1, 44_100),
        duration: None,
        start_time: None,
        params,
    }
}

/// Presentation rank of each packet of a 12-frame group in decode
/// order: I P B B P B B P B B P B.
const RANKS: [i64; 12] = [0, 3, 1, 2, 6, 4, 5, 9, 7, 8, 11, 10];

/// `frames` video packets (reordered when `reordered`, the first
/// presented `start` frames in) interleaved with audio packets on
/// `audio_tracks` tracks.
fn packets(frames: usize, reordered: bool, start: i64, audio_tracks: u32) -> Vec<Packet> {
    let vtb = TimeBase::new(1001, 30_000);
    let atb = TimeBase::new(1, 44_100);
    let mut out = Vec::new();
    let mut audio_at = vec![0i64; audio_tracks as usize];
    for k in 0..frames {
        let rank = if reordered {
            (k / 12) as i64 * 12 + RANKS[k % 12]
        } else {
            k as i64
        };
        let mut p = Packet::new(0, vtb, vec![k as u8; 5 + k % 7]);
        p.pts = Some(start + rank);
        p.dts = Some(start + k as i64 - i64::from(reordered));
        p.duration = Some(1);
        p.flags.keyframe = k % 12 == 0;
        out.push(p);
        // Audio up to this frame's time.
        let until = (k as i64 + 1) * 1001 * 44_100 / 30_000;
        for (a, at) in audio_at.iter_mut().enumerate() {
            while *at < until {
                let mut p = Packet::new(1 + a as u32, atb, vec![(*at / 1152) as u8; 30 + a]);
                p.pts = Some(*at);
                p.dts = Some(*at);
                p.duration = Some(1152);
                p.flags.keyframe = true;
                out.push(p);
                *at += 1152;
            }
        }
    }
    out
}

fn mux(streams: &[StreamInfo], packets: &[Packet], options: Mp4MuxerOptions) -> Vec<u8> {
    let sink = Sink::default();
    let ws: Box<dyn WriteSeek> = Box::new(sink.clone());
    let mut m: Box<dyn Muxer> =
        oxideav_mp4::muxer::open_with_options(ws, streams, options).expect("open");
    m.write_header().expect("header");
    for p in packets {
        m.write_packet(p).expect("packet");
    }
    m.write_trailer().expect("trailer");
    drop(m);
    let bytes = sink.0.lock().unwrap();
    bytes.get_ref().clone()
}

#[test]
fn written_files_read_alike_both_ways() {
    let layouts: [(&str, Mp4MuxerOptions); 5] = [
        ("default", Mp4MuxerOptions::default()),
        ("faststart", Mp4MuxerOptions::default().with_faststart(true)),
        (
            "track runs, compact sizes",
            Mp4MuxerOptions::default()
                .with_chunking(ChunkPolicy::TrackRuns)
                .with_compact_sample_sizes(true),
        ),
        (
            "packet boundaries",
            Mp4MuxerOptions::default().with_chunking(ChunkPolicy::PacketBoundaries),
        ),
        (
            "no edit list",
            Mp4MuxerOptions::default().with_write_edit_list(false),
        ),
    ];
    let mut files = 0;
    for (name, options) in layouts {
        for frames in [1usize, 2, 13, 150] {
            for reordered in [false, true] {
                for start in [0i64, 9] {
                    for audio_tracks in [0u32, 1, 2] {
                        let mut streams = vec![video()];
                        streams.extend((0..audio_tracks).map(|a| audio(1 + a)));
                        let list = packets(frames, reordered, start, audio_tracks);
                        let bytes = mux(&streams, &list, options.clone());
                        let what = format!(
                            "{name}, {frames} frames, reordered {reordered}, start {start}, \
                             {audio_tracks} audio tracks"
                        );
                        match common::open_modes_agree(&bytes, 40) {
                            Ok(true) => files += 1,
                            Ok(false) => panic!("{what}: does not open"),
                            Err(e) => panic!("{what}: {e}"),
                        }
                    }
                }
            }
        }
    }
    assert_eq!(files, 5 * 4 * 2 * 2 * 3);
}

/// An audio-only file: every sample a sync sample, presented in decode
/// order — the seek that is answered from the time-to-sample runs.
#[test]
fn audio_only_seeks_alike() {
    let streams = [StreamInfo {
        index: 0,
        ..audio(0)
    }];
    let atb = streams[0].time_base;
    for (count, step) in [(1usize, 1152i64), (2, 1152), (997, 1152), (400, 37)] {
        let list: Vec<Packet> = (0..count)
            .map(|k| {
                let mut p = Packet::new(0, atb, vec![k as u8; 20 + k % 3]);
                // Every fifth packet twice as long: more than one run.
                let at = k as i64 * step + (k as i64 / 5) * step;
                p.pts = Some(at - 1105);
                p.dts = Some(at - 1105);
                p.flags.keyframe = true;
                p
            })
            .collect();
        for options in [
            Mp4MuxerOptions::default(),
            Mp4MuxerOptions::default().with_chunking(ChunkPolicy::TrackRuns),
        ] {
            let bytes = mux(&streams, &list, options);
            assert_eq!(
                common::open_modes_agree(&bytes, 300),
                Ok(true),
                "{count} packets"
            );
        }
    }
}

/// Edit lists that reorder nothing but cut, delay and split, and a
/// `roll` sample group that moves a seek back.
#[test]
fn edit_lists_and_roll_groups_read_alike() {
    let streams = [video(), audio(1)];
    let list = packets(60, true, 0, 1);
    let edit = |segment_duration, media_time| EditListEntry {
        segment_duration,
        media_time,
        media_rate_integer: 1,
        media_rate_fraction: 0,
    };
    let lists: [Vec<EditListEntry>; 4] = [
        vec![edit(0, 3003)],
        vec![edit(500, -1), edit(0, 1001)],
        vec![edit(400, 2002), edit(300, -1), edit(600, 30_030)],
        vec![edit(700, 20_020), edit(500, 2002)],
    ];
    for entries in lists {
        let options = Mp4MuxerOptions::default()
            .with_movie_timescale(1000)
            .with_track_edit_lists(vec![
                TrackEditList::default()
                    .with_stream_index(0)
                    .with_entries(entries.clone()),
            ]);
        let bytes = mux(&streams, &list, options);
        assert_eq!(
            common::open_modes_agree(&bytes, 120),
            Ok(true),
            "{entries:?}"
        );
    }
    for (distance, sync_every) in [
        (-1i16, 1usize),
        (-3, 1),
        (-40, 1),
        (-1, 4),
        (-4, 4),
        (-8, 4),
        (-6, 4),
        (-2, 7),
    ] {
        // With `sync_every` > 1 only some audio packets are sync
        // samples (the track gets a sync table): the seek steps back
        // by the distance, then to the sync sample at or before.
        let list: Vec<Packet> = {
            let mut n = 0usize;
            list.iter()
                .cloned()
                .map(|mut p| {
                    if p.stream_index == 1 {
                        p.flags.keyframe = n.is_multiple_of(sync_every);
                        n += 1;
                    }
                    p
                })
                .collect()
        };
        let groups = TrackSampleGroups::default()
            .with_stream_index(1)
            .with_sgpd(vec![SampleGroupDescription {
                grouping_type: *b"roll",
                default_sample_description_index: None,
                entries: vec![distance.to_be_bytes().to_vec()],
            }])
            .with_sbgp(vec![SampleToGroup {
                grouping_type: *b"roll",
                grouping_type_parameter: None,
                entries: vec![(u32::MAX, 1)],
            }]);
        let options = Mp4MuxerOptions::default().with_track_sample_groups(vec![groups]);
        let bytes = mux(&streams, &list, options);
        assert_eq!(
            common::open_modes_agree(&bytes, 120),
            Ok(true),
            "roll {distance}, sync every {sync_every}"
        );
    }
}

/// Every committed fixture — files from black-box muxers
/// (uncompressed audio delivered several table samples to a packet,
/// big-endian samples, edit lists, `roll` groups, fragments, which are
/// expanded either way) and, under `on_demand/`, files whose tables a
/// fuzzer bent until the two ways of reading them disagreed:
///
/// * `unused-chunks.mp4` — a sample-to-chunk run that puts every
///   sample in the first chunk and leaves four chunk offsets unused; a
///   seek placed the track by those offsets and found nothing.
#[test]
fn fixtures_read_alike_both_ways() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut files = 0;
    for dir in ["", "blackbox", "on_demand", "params"] {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if !matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("mp4" | "mov" | "ismv" | "m4a")
            ) {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            match common::open_modes_agree(&bytes, 200) {
                Ok(true) => files += 1,
                Ok(false) => panic!("{}: does not open", path.display()),
                Err(e) => panic!("{}: {e}", path.display()),
            }
        }
    }
    assert!(files >= 20, "{files} fixtures");
}
