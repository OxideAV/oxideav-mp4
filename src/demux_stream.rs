//! Movie fragments read as they arrive.
//!
//! [`open`](super::open) wants the whole presentation behind a
//! seekable input. Streaming delivery is the one shape that is not
//! that: one init segment (`ftyp` + `moov` with `mvex`), then media
//! segments (`styp`, sometimes `sidx` / `emsg` / `prft`, then `moof` +
//! `mdat`) fetched one at a time, for minutes or hours, with no end at
//! all when live.
//!
//! [`FragmentDemuxer`] reads that shape forwards only. Bytes go in —
//! pushed by the caller in chunks of any size, or pulled from a plain
//! [`Read`] — and packets come out as soon as the bytes of each sample
//! are there. It never seeks, never needs the input's length, and
//! holds only what has been given to it and not yet handed out: a
//! fragment's samples are dropped as they are read and the bytes
//! behind them released.
//!
//! The box walk is lazy: a `moof` is parsed when the packets of the one
//! before it are out, so what is kept is one fragment's sample list
//! whatever was pushed ahead.

use std::collections::VecDeque;
use std::io::Read;

use oxideav_core::{
    AttachedPicture, CodecId, CodecResolver, CodecTag, Demuxer, Error, Packet, ProbeContext,
    ReadSeek, Result, StreamInfo, TimeBase,
};

use super::{
    EmptyDurationRecord, MoofPsshRecord, MoofRecord, PiffSencRecord, PrftRecord, SaiRecord,
    SampleRef, SencRecord, SidxRecord, Track, TrafSampleGroupRecord, audio_roll_distance,
    build_elst_timeline, build_stream_info, expand_tracks, fix_legacy_pcm_sample_sizes, parse_moof,
    parse_moov, parse_prft, parse_sidx, swap_sample_bytes,
};
use crate::boxes::{EMSG, FTYP, MFHD, MOOF, MOOV, PRFT, SIDX, STYP, TFDT, TFHD, TRAF};
use crate::cenc::{PiffTencBox, PsshBox};
use crate::emsg::{EmsgBox, parse_emsg_box};

/// Default for [`FragmentDemuxer::set_max_box_size`]: the largest
/// `moov` / `moof` / `sidx` / `emsg` / `prft` held whole.
pub const DEFAULT_MAX_STREAM_BOX_SIZE: u64 = 64 << 20;
/// Default for [`FragmentDemuxer::set_max_buffered_bytes`].
pub const DEFAULT_MAX_BUFFERED_BYTES: u64 = 1 << 30;
/// Default for [`FragmentDemuxer::set_max_fragment_samples`].
pub const DEFAULT_MAX_FRAGMENT_SAMPLES: u64 = 1 << 20;

/// Bytes a reader-backed demuxer asks its input for at a time.
const READ_CHUNK: usize = 64 * 1024;

/// What [`FragmentDemuxer::poll_event`] hands out, in stream order.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum FragmentEvent {
    /// The next packet.
    Packet(Packet),
    /// A `moov` that arrived in the stream (or the one given to
    /// [`FragmentDemuxer::set_init`]) is now in force:
    /// [`FragmentDemuxer::streams`] describes the new streams, and
    /// every packet from here on belongs to them. Not sent for a
    /// `moov` identical to the one in force, nor for the one a
    /// constructor consumed.
    StreamParams {
        /// [`FragmentDemuxer::stream_params_generation`] from here on.
        generation: u64,
    },
    /// A `moof` was read; its packets follow.
    Fragment(FragmentInfo),
    /// A `sidx` (ISO/IEC 14496-12 §8.16.3) that preceded the fragments
    /// it indexes. Its byte offsets are positions in the resource when
    /// the demuxer knows them (see
    /// [`FragmentDemuxer::push_segment_at`]), else in the bytes pushed
    /// so far ([`FragmentDemuxer::position`]).
    Sidx(SidxRecord),
    /// An `emsg` (ISO/IEC 23009-1 §5.10.3.3), placed before the `moof`
    /// of the segment it applies to.
    Emsg(EmsgBox),
    /// A `prft` (ISO/IEC 14496-12 §8.16.5), which relates to the
    /// `moof` that follows.
    Prft(PrftRecord),
}

/// One movie fragment (`moof`), as told before its packets.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct FragmentInfo {
    /// `mfhd.sequence_number` (§8.8.5).
    pub sequence_number: u32,
    /// Where the `moof` starts in the bytes pushed so far.
    pub position: u64,
    /// One entry per track fragment that has samples or adds empty
    /// time, in `traf` order.
    pub tracks: Vec<FragmentTrackInfo>,
}

impl FragmentInfo {
    /// The earliest presentation time of the fragment and where its
    /// last sample ends, in microseconds, over every track:
    /// `(start, end)`. `None` for a fragment without samples.
    pub fn span_micros(&self) -> Option<(i64, i64)> {
        let mut span: Option<(i64, i64)> = None;
        for t in self.tracks.iter().filter(|t| t.sample_count > 0) {
            let micros = |v: i64| {
                let tb = t.time_base.0;
                if tb.den <= 0 {
                    return 0;
                }
                (i128::from(v) * i128::from(tb.num) * 1_000_000 / i128::from(tb.den)) as i64
            };
            let start = micros(t.earliest_presentation_time);
            let end = micros(t.first_decode_time.saturating_add(t.duration));
            span = Some(match span {
                None => (start, end),
                Some((s, e)) => (s.min(start), e.max(end)),
            });
        }
        span
    }
}

/// One track's part of a movie fragment.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct FragmentTrackInfo {
    /// Index into [`FragmentDemuxer::streams`].
    pub stream_index: u32,
    /// The units of the times below (the track's media timescale).
    pub time_base: TimeBase,
    /// Decode time of the track fragment's first sample on the media
    /// timeline: `tfdt.base_media_decode_time` (§8.8.12) when the
    /// fragment states it, else where the previous fragment ended.
    pub first_decode_time: i64,
    /// False when the fragment has no `tfdt` and
    /// [`Self::first_decode_time`] was carried over.
    pub decode_time_stated: bool,
    /// The smallest packet `pts` of the track fragment (presentation
    /// timeline: composition offsets and the edit list applied).
    /// Equals the first decode time for a fragment without samples.
    pub earliest_presentation_time: i64,
    /// Sum of the sample durations (or the empty time the fragment
    /// adds).
    pub duration: i64,
    /// Samples the track fragment holds.
    pub sample_count: u32,
    /// The first sample in decode order is a sync sample.
    pub starts_with_sync: bool,
}

/// Where the bytes after a boundary lie in the resource they came from.
#[derive(Clone, Copy)]
enum Origin {
    /// As before the boundary.
    Keep,
    /// Not known: a fragment that addresses its data by absolute
    /// offset cannot be read.
    Unknown,
    /// At this offset.
    At(u64),
}

/// A point in the pushed bytes where a top-level box starts by the
/// caller's word, and what changes there.
struct Mark {
    pos: u64,
    origin: Origin,
    /// A `tfdt`-less fragment after this point is not timed from the
    /// end of the one before it.
    reset_times: bool,
    /// The streams from here on.
    init: Option<Box<InitState>>,
}

/// The bytes pushed and not yet released.
#[derive(Default)]
struct Window {
    buf: Vec<u8>,
    /// `buf[head..]` is held.
    head: usize,
    /// Stream position of `buf[head]`. With nothing held it may lie
    /// beyond `write_pos`: bytes pushed below it are dropped unread.
    start: u64,
    /// Stream position of the next byte pushed.
    write_pos: u64,
}

impl Window {
    fn held(&self) -> usize {
        self.buf.len() - self.head
    }

    fn push(&mut self, mut bytes: &[u8]) {
        if self.held() == 0 && self.start > self.write_pos {
            let drop = usize::try_from(self.start - self.write_pos)
                .unwrap_or(usize::MAX)
                .min(bytes.len());
            self.write_pos += drop as u64;
            bytes = &bytes[drop..];
        }
        if bytes.is_empty() {
            return;
        }
        if self.held() == 0 {
            self.buf.clear();
            self.head = 0;
            self.start = self.write_pos;
        }
        self.buf.extend_from_slice(bytes);
        self.write_pos += bytes.len() as u64;
    }

    /// The `len` bytes at stream position `at`, when all are held.
    fn get(&self, at: u64, len: usize) -> Option<&[u8]> {
        let rel = usize::try_from(at.checked_sub(self.start)?).ok()?;
        let end = rel.checked_add(len)?;
        self.buf[self.head..].get(rel..end)
    }

    /// Release everything below stream position `to`.
    fn discard_to(&mut self, to: u64) {
        if to <= self.start {
            return;
        }
        let held = self.held() as u64;
        if to - self.start >= held {
            // Past everything held (and maybe past what was pushed).
            if self.buf.capacity() > 4 << 20 {
                self.buf = Vec::new();
            } else {
                self.buf.clear();
            }
            self.head = 0;
            self.start = to;
            return;
        }
        self.head += (to - self.start) as usize;
        self.start = to;
        if self.head >= 64 * 1024 && self.head * 2 >= self.buf.len() {
            self.buf.drain(..self.head);
            self.head = 0;
        }
    }

    /// Stop dropping unread bytes: what is pushed next is kept.
    fn keep_from_here(&mut self) {
        if self.held() == 0 && self.start > self.write_pos {
            self.start = self.write_pos;
        }
    }
}

/// A sample entry the caller's codec resolver named, kept so a `moov`
/// that arrives later in the stream (with no resolver at hand) names
/// the same codec.
type Resolution = (CodecTag, CodecId);

/// Answers from what an earlier resolver said.
struct Replay<'a>(&'a [Resolution]);

impl CodecResolver for Replay<'_> {
    fn resolve_tag(&self, ctx: &ProbeContext) -> Option<CodecId> {
        self.0
            .iter()
            .find(|(tag, _)| tag == ctx.tag)
            .map(|(_, id)| id.clone())
    }
}

/// Passes through to a resolver and notes what it answered.
struct Recording<'a> {
    inner: &'a dyn CodecResolver,
    seen: std::sync::Mutex<Vec<Resolution>>,
}

impl CodecResolver for Recording<'_> {
    fn resolve_tag(&self, ctx: &ProbeContext) -> Option<CodecId> {
        let id = self.inner.resolve_tag(ctx)?;
        if let Ok(mut seen) = self.seen.lock()
            && !seen.iter().any(|(tag, _)| tag == ctx.tag)
        {
            seen.push((ctx.tag.clone(), id.clone()));
        }
        Some(id)
    }
}

/// Everything a `moov` says.
struct InitState {
    /// The `moov` body, to tell a repeated init segment from a new one.
    moov: Vec<u8>,
    tracks: Vec<Track>,
    streams: Vec<StreamInfo>,
    pcm_swap: Vec<usize>,
    metadata: Vec<(String, String)>,
    pictures: Vec<AttachedPicture>,
    duration_micros: i64,
    psshes: Vec<PsshBox>,
    piff_psshes: Vec<PsshBox>,
    piff_tencs: Vec<Option<PiffTencBox>>,
    fragmented: bool,
    /// Samples of the `moov`'s own tables, in file order, at offsets
    /// in the resource.
    resident: Vec<SampleRef>,
    resolutions: Vec<Resolution>,
}

fn build_init(
    moov: &[u8],
    codecs: &dyn CodecResolver,
    known: &[Resolution],
    max_samples: u64,
) -> Result<InitState> {
    // The input's length is not known here, so the sample tables are
    // bounded by a count instead of by the bytes behind them.
    let mut parsed = parse_moov(moov, u64::MAX)?;
    if parsed.tracks.is_empty() {
        return Err(Error::invalid("MP4: no tracks"));
    }
    let listed: u64 = parsed.tracks.iter().map(|t| t.stsz.len() as u64).sum();
    if listed > max_samples {
        return Err(Error::unsupported(format!(
            "MP4: {listed} samples in the moov's tables, more than a forward-only read keeps \
             ({max_samples}); open the file with the seekable demuxer"
        )));
    }
    let movie_timescale = parsed.movie_timescale;
    for t in &mut parsed.tracks {
        t.elst_timeline = build_elst_timeline(&t.elst, movie_timescale, t.timescale);
        fix_legacy_pcm_sample_sizes(t);
    }
    let recording = Recording {
        inner: codecs,
        seen: std::sync::Mutex::new(known.to_vec()),
    };
    let mut streams: Vec<StreamInfo> = Vec::with_capacity(parsed.tracks.len());
    for (i, t) in parsed.tracks.iter().enumerate() {
        let mut s = build_stream_info(i as u32, t, &recording);
        // Neither is known before the fragments are read: the media
        // header's duration covers the moov's own samples only
        // (§8.4.2.3), and the first presented time is the first
        // fragment's to say.
        let unknown = t.duration.is_none_or(|d| {
            d == 0 || d == u64::MAX || (t.mdhd_version == 0 && d == u64::from(u32::MAX))
        });
        if unknown {
            s.duration = None;
        }
        s.start_time = None;
        // The picture's geometry is the moov's to say (track and movie
        // matrices, `pasp`, `clap`, `fiel`), as for a complete file.
        if t.media_type == oxideav_core::MediaType::Video {
            let (w, h) = (s.params.width, s.params.height);
            s.params.geometry = super::geometry::video_geometry(t, &parsed.movie_matrix, w, h);
        }
        // §10.1 roll distance, from the track's own description (one
        // that only a fragment carries is in
        // `fragment_sample_groups`).
        if let Some(r) = audio_roll_distance(t, std::iter::empty()) {
            s.params
                .options
                .insert("audio_roll_distance".to_string(), r.to_string());
        }
        streams.push(s);
    }
    let mut resident: Vec<SampleRef> = Vec::new();
    if listed > 0 {
        expand_tracks(&parsed.tracks, &mut resident)?;
        if !resident.is_sorted_by_key(|s| s.offset) {
            resident.sort_by_key(|s| s.offset);
        }
    }
    let effective = parsed
        .mehd_fragment_duration
        .filter(|&d| d > 0)
        .unwrap_or(parsed.movie_duration);
    let duration_micros = if movie_timescale > 0 && effective > 0 {
        (i128::from(effective) * 1_000_000 / i128::from(movie_timescale)) as i64
    } else {
        0
    };
    let mut metadata = parsed.metadata;
    if let Some(d) = parsed.mehd_fragment_duration {
        metadata.push(("mehd_fragment_duration".to_string(), d.to_string()));
    }
    Ok(InitState {
        moov: moov.to_vec(),
        pcm_swap: parsed
            .tracks
            .iter()
            .map(|t| t.pcm.map_or(0, |l| l.swap_width()))
            .collect(),
        piff_tencs: parsed.tracks.iter().map(|t| t.piff_tenc.clone()).collect(),
        tracks: parsed.tracks,
        streams,
        metadata,
        pictures: parsed.pictures,
        duration_micros,
        psshes: parsed.psshes,
        piff_psshes: parsed.piff_psshes,
        fragmented: parsed.fragmented,
        resident,
        resolutions: recording.seen.into_inner().unwrap_or_default(),
    })
}

/// A top-level box header read from held bytes.
struct TopBox {
    fourcc: [u8; 4],
    header_len: u64,
    /// Whole box, header included; `None` when it runs to the end of
    /// the input (§4.2, size 0).
    total: Option<u64>,
}

/// The header of the box at the start of `head`: `Ok(None)` when more
/// bytes are needed to tell.
fn top_box(head: &[u8]) -> Result<Option<TopBox>> {
    if head.len() < 8 {
        return Ok(None);
    }
    let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let fourcc = [head[4], head[5], head[6], head[7]];
    let (header_len, total) = match size32 {
        0 => (8, None),
        1 => {
            if head.len() < 16 {
                return Ok(None);
            }
            let large = u64::from_be_bytes([
                head[8], head[9], head[10], head[11], head[12], head[13], head[14], head[15],
            ]);
            if large < 16 {
                return Err(Error::invalid("MP4: box largesize < 16"));
            }
            (16, Some(large))
        }
        n if n < 8 => return Err(Error::invalid("MP4: box size < 8")),
        n => (8, Some(u64::from(n))),
    };
    Ok(Some(TopBox {
        fourcc,
        header_len,
        total,
    }))
}

/// Boxes the walk reads whole; every other one is stepped over by its
/// header alone.
fn read_whole(fourcc: &[u8; 4]) -> bool {
    matches!(*fourcc, MOOV | MOOF | SIDX | EMSG | PRFT | FTYP | STYP)
}

/// What a `moof` says before its runs are walked.
#[derive(Default)]
struct MoofBrief {
    sequence_number: u32,
    /// Per `traf`: `(track_ID, tf_flags, has tfdt)`.
    trafs: Vec<(u32, u32, bool)>,
}

/// The direct children of a box body: `(type, payload)`. Stops at the
/// first child that does not fit.
fn children(body: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut rest = body;
    std::iter::from_fn(move || {
        let b = top_box(rest).ok()??;
        let total = match b.total {
            Some(t) => usize::try_from(t).ok()?,
            None => rest.len(),
        };
        if total > rest.len() {
            return None;
        }
        let payload = &rest[b.header_len as usize..total];
        rest = &rest[total..];
        Some((b.fourcc, payload))
    })
}

fn brief_moof(body: &[u8]) -> MoofBrief {
    let mut out = MoofBrief::default();
    for (fourcc, payload) in children(body) {
        match fourcc {
            MFHD if payload.len() >= 8 => {
                out.sequence_number =
                    u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
            }
            TRAF => {
                let mut tfhd: Option<(u32, u32)> = None;
                let mut tfdt = false;
                for (kind, p) in children(payload) {
                    match kind {
                        TFHD if p.len() >= 8 => {
                            tfhd = Some((
                                u32::from_be_bytes([p[4], p[5], p[6], p[7]]),
                                u32::from_be_bytes([0, p[1], p[2], p[3]]),
                            ));
                        }
                        TFDT => tfdt = true,
                        _ => {}
                    }
                }
                if let Some((id, flags)) = tfhd {
                    out.trafs.push((id, flags, tfdt));
                }
            }
            _ => {}
        }
    }
    out
}

/// The per-fragment records of the `moof` whose packets are being
/// read.
#[derive(Default)]
struct FragmentRecords {
    senc: Vec<SencRecord>,
    sai: Vec<SaiRecord>,
    psshes: Vec<MoofPsshRecord>,
    sample_groups: Vec<TrafSampleGroupRecord>,
    piff_senc: Vec<PiffSencRecord>,
    piff_psshes: Vec<MoofPsshRecord>,
    empty_durations: Vec<EmptyDurationRecord>,
}

/// One parsed `moof`.
struct ParsedFragment {
    /// In file order, at offsets in the space `moof_start` was given
    /// in.
    samples: Vec<SampleRef>,
    records: FragmentRecords,
    info: FragmentInfo,
}

fn parse_fragment(
    body: Vec<u8>,
    moof_start: u64,
    position: u64,
    tracks: &[Track],
    streams: &[StreamInfo],
    next_dts: &mut [i64],
    max_samples: u64,
) -> Result<ParsedFragment> {
    let brief = brief_moof(&body);
    let before: Vec<i64> = next_dts.to_vec();
    let record = MoofRecord { moof_start, body };
    let mut samples: Vec<SampleRef> = Vec::new();
    let mut records = FragmentRecords::default();
    let mut budget = max_samples;
    let parsed = parse_moof(
        &record,
        tracks,
        &mut samples,
        next_dts,
        &mut records.senc,
        &mut records.sai,
        &mut records.psshes,
        &mut records.sample_groups,
        &mut records.piff_senc,
        &mut records.piff_psshes,
        &mut records.empty_durations,
        &mut budget,
    );
    if let Err(e) = parsed {
        // The fragment is dropped whole: its tracks stay where they
        // were.
        next_dts.copy_from_slice(&before);
        return Err(e);
    }
    // Per stream, from the samples in decode order (as the runs list
    // them).
    let mut per: Vec<Option<FragmentTrackInfo>> = vec![None; tracks.len()];
    for s in &samples {
        let i = s.track_idx as usize;
        let slot = per[i].get_or_insert(FragmentTrackInfo {
            stream_index: s.track_idx,
            time_base: streams[i].time_base,
            first_decode_time: s.media_dts,
            decode_time_stated: false,
            earliest_presentation_time: s.pts(),
            duration: 0,
            sample_count: 0,
            starts_with_sync: s.keyframe,
        });
        slot.earliest_presentation_time = slot.earliest_presentation_time.min(s.pts());
        slot.duration = slot.duration.saturating_add(s.duration());
        slot.sample_count += 1;
    }
    let mut listed: Vec<FragmentTrackInfo> = Vec::new();
    for &(track_id, _, stated) in &brief.trafs {
        let Some(i) = tracks.iter().position(|t| t.track_id == track_id) else {
            continue;
        };
        if listed.iter().any(|t| t.stream_index == i as u32) {
            continue;
        }
        let mut info = per[i].unwrap_or(FragmentTrackInfo {
            stream_index: i as u32,
            time_base: streams[i].time_base,
            first_decode_time: before[i],
            decode_time_stated: false,
            earliest_presentation_time: before[i],
            // Empty time (§8.8.7.1 duration-is-empty), or nothing.
            duration: next_dts[i].saturating_sub(before[i]).max(0),
            sample_count: 0,
            starts_with_sync: false,
        });
        info.decode_time_stated = stated;
        listed.push(info);
    }
    if !samples.is_sorted_by_key(|s| s.offset) {
        samples.sort_by_key(|s| s.offset);
    }
    Ok(ParsedFragment {
        samples,
        records,
        info: FragmentInfo {
            sequence_number: brief.sequence_number,
            position,
            tracks: listed,
        },
    })
}

/// A seekable input read forwards only.
struct ForwardOnly(Box<dyn ReadSeek>);

impl Read for ForwardOnly {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

/// What became of the sample at the head of the queue.
enum Sampled {
    Packet(Packet),
    /// Its bytes are not all there yet.
    Waiting,
    /// It was dropped; the queue moved on.
    Dropped,
}

/// How one step of the read went.
enum Step {
    /// Something moved; look again.
    Again,
    /// Nothing more can be done with the bytes held.
    Starved,
}

/// A demuxer for movie fragments that arrive over time: an init
/// segment, then media segments, read forwards only.
///
/// ```no_run
/// # fn fetch(_: usize) -> Option<Vec<u8>> { None }
/// # fn main() -> oxideav_core::Result<()> {
/// # let (init, codecs) = (Vec::<u8>::new(), oxideav_core::NullCodecResolver);
/// use oxideav_mp4::FragmentDemuxer;
///
/// // ftyp + moov (+ mvex): the streams and their parameters.
/// let mut dmx = FragmentDemuxer::from_init(&init, &codecs)?;
/// let mut n = 0;
/// while let Some(segment) = fetch(n) {
///     // styp / sidx / emsg / prft, then moof + mdat, one or several.
///     dmx.push_segment(&segment)?;
///     while let Some(packet) = dmx.poll_packet()? {
///         // None: what was pushed is used up (not the end).
///         let _ = packet;
///     }
///     n += 1;
/// }
/// dmx.end(); // Eof once the packets of the last segment are out.
/// # Ok(()) }
/// ```
///
/// Three ways in:
///
/// * [`from_init`](Self::from_init), then
///   [`push_segment`](Self::push_segment) per media segment: HLS, DASH
///   and CMAF as a player fetches them.
/// * [`new`](Self::new), then [`push`](Self::push) with the bytes of
///   one resource in chunks of any size: a fragmented file as it
///   downloads.
/// * [`from_reader`](Self::from_reader): the same resource behind a
///   plain [`Read`] (a pipe, a socket). This is what the registry opens
///   under the names `dash` and `cmaf`, through the [`Demuxer`] trait.
///
/// # Positions
///
/// A fragment whose `tfhd` sets `default-base-is-moof` (CMAF requires
/// it), or states no base at all, addresses its samples from its own
/// `moof`, and reads the same wherever its segment came from. One that
/// states an absolute `base_data_offset` (§8.8.7.1) means an offset in
/// the resource: it is read when the demuxer knows where its bytes lie
/// there — from the start with [`new`](Self::new) /
/// [`from_reader`](Self::from_reader), or as
/// [`push_segment_at`](Self::push_segment_at) says — and is refused
/// with [`Error::Unsupported`] otherwise, as after
/// [`from_init`](Self::from_init) (an init segment is a resource of
/// its own).
///
/// # Timestamps
///
/// As [`Mp4Demuxer`](super::Mp4Demuxer) gives them: `dts` from `tfdt`
/// plus the run's durations, `pts` with the composition offset, both
/// through the track's edit list, in the track's timescale. A fragment
/// without `tfdt` continues from the previous one;
/// [`discontinuity`](Self::discontinuity) says when it must not.
///
/// # Not here
///
/// Seeking (the caller picks the segment), the per-sample tables a
/// complete file allows ([`Mp4Demuxer::samples`](super::Mp4Demuxer::samples)),
/// and what only the whole file states: a stream's `start_time`, its
/// `duration` when the `moov` leaves it out, a video stream's nominal
/// `frame_rate`, and the gapless figures (`params.gapless` stays
/// unspecified). An input that ends inside a box or a sample is
/// counted ([`truncations`](Self::truncations)) and ends with
/// [`Error::Eof`]; it is not the `UnexpectedEof` I/O error the
/// seekable demuxer gives for a file cut short.
pub struct FragmentDemuxer {
    window: Window,
    /// Stream position of the next top-level box header.
    pos: u64,
    marks: VecDeque<Mark>,
    /// Resource offset minus stream position, for the bytes at `pos`.
    delta: Option<u64>,
    /// The box that moved `pos` runs to the end of its segment.
    open_ended: bool,
    /// The walk met something that is not a box: bytes are dropped
    /// until the next boundary.
    lost: bool,
    ended: bool,
    /// Samples of the fragment (or `moov`) being read, in file order,
    /// at stream positions.
    queue: VecDeque<SampleRef>,
    events: VecDeque<FragmentEvent>,
    init: Option<InitState>,
    generation: u64,
    /// Per track: where a fragment without `tfdt` starts.
    next_dts: Vec<i64>,
    records: FragmentRecords,
    fragment: Option<FragmentInfo>,
    major_brand: Option<[u8; 4]>,
    last_sdi: Option<u32>,
    truncations: u64,
    /// The boundary the last truncation was counted at.
    last_cut: Option<u64>,
    /// Where the box that listed the queued samples starts.
    base: u64,
    max_box: u64,
    max_buffered: u64,
    max_samples: u64,
    source: Option<Box<dyn Read + Send>>,
    scratch: Vec<u8>,
}

impl Default for FragmentDemuxer {
    fn default() -> Self {
        Self::new()
    }
}

impl FragmentDemuxer {
    /// A demuxer with no streams yet, for the bytes of one resource
    /// from its first: [`push`](Self::push) them in order. The `moov`
    /// is read when it arrives ([`FragmentEvent::StreamParams`]); its
    /// sample entries are named from this crate's own table of codecs.
    /// Use [`from_init`](Self::from_init) or [`set_init`](Self::set_init)
    /// to have a codec registry name them.
    pub fn new() -> Self {
        Self {
            window: Window::default(),
            pos: 0,
            marks: VecDeque::new(),
            delta: Some(0),
            open_ended: false,
            lost: false,
            ended: false,
            queue: VecDeque::new(),
            events: VecDeque::new(),
            init: None,
            generation: 0,
            next_dts: Vec::new(),
            records: FragmentRecords::default(),
            fragment: None,
            major_brand: None,
            last_sdi: None,
            truncations: 0,
            last_cut: None,
            base: 0,
            max_box: DEFAULT_MAX_STREAM_BOX_SIZE,
            max_buffered: DEFAULT_MAX_BUFFERED_BYTES,
            max_samples: DEFAULT_MAX_FRAGMENT_SAMPLES,
            source: None,
            scratch: Vec::new(),
        }
    }

    /// A demuxer for the streams of an init segment (`ftyp` + `moov`,
    /// the `moov` usually with `mvex` and no samples), given whole.
    /// Media segments follow with [`push_segment`](Self::push_segment).
    ///
    /// The init segment is taken as a resource of its own: what is
    /// pushed afterwards has no known place in it (see the type's
    /// notes on positions). For a file whose first bytes these are,
    /// use [`new`](Self::new) and [`push`](Self::push).
    pub fn from_init(init: &[u8], codecs: &dyn CodecResolver) -> Result<Self> {
        let mut d = Self::new();
        d.window.push(init);
        d.settle_init(codecs)?;
        d.marks.push_back(Mark {
            pos: d.window.write_pos,
            origin: Origin::Unknown,
            reset_times: false,
            init: None,
        });
        Ok(d)
    }

    /// A demuxer over a forward-only input: the bytes of one resource
    /// from its first (an init segment and the media segments after
    /// it, or a fragmented file). Reads up to the `moov` before
    /// returning, so the streams are known; nothing is ever sought.
    /// (An input that would block before its `moov` is whole fails
    /// here with [`Error::NeedMore`]; [`new`](Self::new) and
    /// [`push`](Self::push) take such an input as it comes.)
    ///
    /// [`Demuxer::next_packet`] then reads as it needs to. A read that
    /// returns 0 bytes is the end of the input ([`Error::Eof`] once
    /// the packets before it are out); one that fails with
    /// [`std::io::ErrorKind::WouldBlock`] means "nothing more yet" and
    /// comes back as [`Error::NeedMore`] — call again later. That is
    /// how an input that is still growing is read.
    pub fn from_reader(input: Box<dyn Read + Send>, codecs: &dyn CodecResolver) -> Result<Self> {
        let mut d = Self::new();
        d.source = Some(input);
        d.settle_init(codecs)?;
        Ok(d)
    }

    /// Run until the first `moov` is in force, with `codecs` naming
    /// its sample entries.
    fn settle_init(&mut self, codecs: &dyn CodecResolver) -> Result<()> {
        let mut early: Vec<FragmentEvent> = Vec::new();
        loop {
            match self.poll_with(Some(codecs)) {
                Ok(Some(FragmentEvent::StreamParams { .. })) => break,
                Ok(Some(other)) => early.push(other),
                Ok(None) => {
                    if self.source.is_some() {
                        match self.fill() {
                            Ok(()) => continue,
                            Err(e) if e.is_eof() => {}
                            Err(e) => return Err(e),
                        }
                    }
                    return Err(Error::invalid("MP4: missing moov box"));
                }
                Err(e) if e.is_eof() => return Err(Error::invalid("MP4: missing moov box")),
                Err(e) => return Err(e),
            }
        }
        for e in early.into_iter().rev() {
            self.events.push_front(e);
        }
        Ok(())
    }

    /// The largest `moov`, `moof`, `sidx`, `emsg` or `prft` that is
    /// read; a larger one is an error
    /// ([`DEFAULT_MAX_STREAM_BOX_SIZE`] unless set). These are the
    /// boxes held whole, so this bounds what a forged size can make
    /// the demuxer wait for.
    pub fn set_max_box_size(&mut self, bytes: u64) {
        self.max_box = bytes;
    }

    /// The most bytes held at once ([`DEFAULT_MAX_BUFFERED_BYTES`]
    /// unless set). A push that would go over is refused with
    /// [`Error::ResourceExhausted`] — read packets first — and a
    /// sample larger than this is skipped with an error.
    pub fn set_max_buffered_bytes(&mut self, bytes: u64) {
        self.max_buffered = bytes;
    }

    /// The most samples one `moof` (or the `moov`'s own tables) may
    /// list ([`DEFAULT_MAX_FRAGMENT_SAMPLES`] unless set). A run that
    /// leaves every field to the defaults lists samples without a byte
    /// each, so a count is the only bound there is.
    pub fn set_max_fragment_samples(&mut self, samples: u64) {
        self.max_samples = samples;
    }

    /// Give the next bytes of the stream: any amount, cut anywhere.
    pub fn push(&mut self, bytes: &[u8]) -> Result<()> {
        if (self.window.held() as u64).saturating_add(bytes.len() as u64) > self.max_buffered {
            return Err(Error::resource_exhausted(format!(
                "MP4: more than {} bytes held unread",
                self.max_buffered
            )));
        }
        self.ended = false;
        self.window.push(bytes);
        Ok(())
    }

    fn boundary(&mut self, origin: Origin, reset_times: bool, init: Option<Box<InitState>>) {
        // Whatever was being skipped ended with the segment before.
        self.window.keep_from_here();
        self.marks.push_back(Mark {
            pos: self.window.write_pos,
            origin,
            reset_times,
            init,
        });
    }

    /// Give a media segment (or the first bytes of one): a top-level
    /// box starts at `bytes[0]`. If the segment before it stopped
    /// short, what was left of it is dropped
    /// ([`truncations`](Self::truncations)) and reading goes on here.
    pub fn push_segment(&mut self, bytes: &[u8]) -> Result<()> {
        self.boundary(Origin::Keep, false, None);
        self.push(bytes)
    }

    /// [`push_segment`](Self::push_segment) for bytes that lie at
    /// `offset` in their resource (0 for a segment that is a file of
    /// its own, the start of the range for a byte-range segment), so
    /// fragments that address their data by absolute
    /// `base_data_offset` can be read.
    pub fn push_segment_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        self.boundary(Origin::At(offset), false, None);
        self.push(bytes)
    }

    /// What is pushed next does not follow what was pushed before (a
    /// seek, a gap): it starts at a top-level box, has no known place
    /// in a resource, and a fragment without `tfdt` in it is timed
    /// from zero rather than from the end of the previous one. What
    /// was pushed before is still read out first;
    /// [`flush`](Self::flush) drops it.
    pub fn discontinuity(&mut self) {
        self.boundary(Origin::Unknown, true, None);
    }

    /// Drop everything pushed and not yet read — bytes, packets and
    /// events — and start afresh as after
    /// [`discontinuity`](Self::discontinuity). The streams stay (and an
    /// init segment given to [`set_init`](Self::set_init) and not yet
    /// reached is put in force by the next read).
    pub fn flush(&mut self) {
        let end = self.window.write_pos;
        self.window.start = self.window.start.min(end);
        self.window.discard_to(end);
        self.queue.clear();
        self.events.clear();
        self.pos = end;
        self.lost = false;
        self.open_ended = false;
        self.ended = false;
        let mut inits: Vec<Box<InitState>> = self.marks.drain(..).filter_map(|m| m.init).collect();
        // Only the last one matters.
        let init = inits.pop();
        self.boundary(Origin::Unknown, true, init);
    }

    /// Switch to the streams of another init segment (`ftyp` + `moov`,
    /// given whole) — another rendition of the same presentation —
    /// from this point of the stream on: what was pushed before is
    /// read out under the streams it came with, then
    /// [`FragmentEvent::StreamParams`] is handed out, then the packets
    /// of what is pushed next. An init segment identical to the one in
    /// force sends no event.
    ///
    /// Fragment timestamps are the timeline: a rendition whose `tfdt`s
    /// continue the previous one's needs nothing more.
    pub fn set_init(&mut self, init: &[u8], codecs: &dyn CodecResolver) -> Result<()> {
        let mut rest = init;
        let mut moov: Option<&[u8]> = None;
        while let Some(b) = top_box(rest)? {
            let total = match b.total {
                Some(t) => usize::try_from(t).unwrap_or(usize::MAX),
                None => rest.len(),
            };
            if total > rest.len() {
                break;
            }
            if b.fourcc == MOOV {
                moov = Some(&rest[b.header_len as usize..total]);
                break;
            }
            rest = &rest[total..];
        }
        let moov = moov.ok_or_else(|| Error::invalid("MP4: missing moov box"))?;
        let known: &[Resolution] = self.init.as_ref().map_or(&[], |i| &i.resolutions);
        let state = build_init(moov, codecs, known, self.max_samples)?;
        if !state.resident.is_empty() {
            return Err(Error::unsupported(
                "MP4: an init segment given apart from its resource cannot hold samples",
            ));
        }
        self.boundary(Origin::Unknown, false, Some(Box::new(state)));
        Ok(())
    }

    /// No more bytes will come. Once the packets of what was pushed
    /// are out, reads return [`Error::Eof`]; a box or a sample cut
    /// short by the end is dropped ([`truncations`](Self::truncations)).
    /// A later push takes it back.
    pub fn end(&mut self) {
        self.ended = true;
    }

    /// The next event: a packet, or something the stream said between
    /// packets. `Ok(None)` when what was pushed is used up — push more
    /// and call again — and [`Error::Eof`] after [`end`](Self::end).
    ///
    /// An error other than `Eof` is about one thing (a fragment that
    /// cannot be parsed, a sample whose bytes are gone): that thing is
    /// skipped and the next call goes on behind it.
    ///
    /// Never reads from the input of
    /// [`from_reader`](Self::from_reader); [`next_event`](Self::next_event)
    /// does.
    pub fn poll_event(&mut self) -> Result<Option<FragmentEvent>> {
        self.poll_with(None)
    }

    /// The next packet, skipping the other events: `Ok(None)` when
    /// what was pushed is used up, [`Error::Eof`] after
    /// [`end`](Self::end). See [`poll_event`](Self::poll_event).
    pub fn poll_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            match self.poll_event()? {
                Some(FragmentEvent::Packet(p)) => return Ok(Some(p)),
                Some(_) => {}
                None => return Ok(None),
            }
        }
    }

    /// [`poll_event`](Self::poll_event) that reads from the input of
    /// [`from_reader`](Self::from_reader) when it needs more:
    /// [`Error::NeedMore`] when there is none to be had right now (no
    /// reader, or one that would block), [`Error::Eof`] at the end.
    pub fn next_event(&mut self) -> Result<FragmentEvent> {
        loop {
            if let Some(e) = self.poll_event()? {
                return Ok(e);
            }
            self.fill()?;
        }
    }

    /// Read one block from the reader, if there is one.
    fn fill(&mut self) -> Result<()> {
        let Some(source) = self.source.as_mut() else {
            return Err(Error::NeedMore);
        };
        if self.ended {
            return Err(Error::Eof);
        }
        // Before reading, so that nothing read is lost to the refusal.
        if self.window.held() as u64 > self.max_buffered {
            return Err(Error::resource_exhausted(format!(
                "MP4: more than {} bytes held unread",
                self.max_buffered
            )));
        }
        if self.scratch.len() != READ_CHUNK {
            self.scratch.resize(READ_CHUNK, 0);
        }
        loop {
            match source.read(&mut self.scratch) {
                Ok(0) => {
                    self.ended = true;
                    return Ok(());
                }
                Ok(n) => {
                    self.window.push(&self.scratch[..n]);
                    return Ok(());
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    return Err(Error::NeedMore);
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn poll_with(&mut self, codecs: Option<&dyn CodecResolver>) -> Result<Option<FragmentEvent>> {
        loop {
            if let Some(e) = self.events.pop_front() {
                return Ok(Some(e));
            }
            let step = if let Some(&s) = self.queue.front() {
                match self.sample(s)? {
                    Sampled::Packet(p) => return Ok(Some(FragmentEvent::Packet(p))),
                    Sampled::Waiting => Step::Starved,
                    Sampled::Dropped => Step::Again,
                }
            } else {
                let step = self.walk(codecs);
                self.trim();
                step?
            };
            if let Step::Starved = step {
                if !self.ended {
                    return Ok(None);
                }
                // The end cut something short.
                if !self.queue.is_empty() || (self.window.held() > 0 && !self.lost) {
                    self.cut_short(self.window.write_pos);
                }
                self.queue.clear();
                self.window.discard_to(self.window.write_pos);
                self.pos = self.pos.max(self.window.write_pos);
                if self.marks.is_empty() {
                    return Err(Error::Eof);
                }
                // Boundaries pushed with nothing behind them (an init
                // segment set last): put them in force, then end.
                self.pos = self.window.write_pos;
                self.lost = false;
                self.apply_marks()?;
            }
        }
    }

    /// Count the segment that ends at `boundary` as cut short, once.
    fn cut_short(&mut self, boundary: u64) {
        if self.last_cut != Some(boundary) {
            self.last_cut = Some(boundary);
            self.truncations += 1;
        }
    }

    /// Release the bytes nothing will ask for again.
    fn trim(&mut self) {
        let mut to = self.pos;
        if let Some(s) = self.queue.front() {
            to = to.min(s.offset);
        }
        if let Some(m) = self.marks.front() {
            to = to.min(m.pos);
        }
        self.window.discard_to(to);
    }

    /// Hand out the sample at the head of the queue.
    fn sample(&mut self, s: SampleRef) -> Result<Sampled> {
        let size = s.size as usize;
        let Some(end) = s.offset.checked_add(u64::from(s.size)) else {
            self.queue.pop_front();
            return Err(Error::invalid(format!(
                "MP4: sample at offset {} with size {} overflows",
                s.offset, s.size
            )));
        };
        if size > 0 && s.offset < self.window.start {
            self.queue.pop_front();
            return Err(Error::unsupported(format!(
                "MP4: sample data at {} lies before what a forward-only read still holds ({})",
                s.offset, self.window.start
            )));
        }
        // Everything from the fragment's start to the sample's end may
        // have to be held at once.
        if size > 0 && end.saturating_sub(self.base) > self.max_buffered {
            self.queue.pop_front();
            self.trim();
            return Err(Error::invalid(format!(
                "MP4: sample of {} bytes at {} cannot be reached within the {} bytes that may \
                 be held",
                s.size, s.offset, self.max_buffered
            )));
        }
        // A segment boundary before the sample's end: the segment was
        // cut short, and so is every sample that reaches past it.
        if let Some(cut) = self.marks.front().map(|m| m.pos).filter(|&m| end > m) {
            let before = self.queue.len();
            self.queue
                .retain(|q| q.offset.saturating_add(u64::from(q.size)) <= cut);
            if self.queue.len() != before {
                self.cut_short(cut);
            }
            self.trim();
            return Ok(Sampled::Dropped);
        }
        let data = if size == 0 {
            Vec::new()
        } else {
            match self.window.get(s.offset, size) {
                Some(d) => d.to_vec(),
                None => {
                    // Step over what follows the `moof` so the bytes
                    // behind the samples already out can go.
                    self.skim();
                    self.trim();
                    return Ok(Sampled::Waiting);
                }
            }
        };
        self.queue.pop_front();
        self.skim();
        self.trim();
        let Some(init) = self.init.as_ref() else {
            self.queue.clear();
            return Ok(Sampled::Dropped);
        };
        let mut data = data;
        if let Some(&width) = init.pcm_swap.get(s.track_idx as usize) {
            swap_sample_bytes(&mut data, width);
        }
        let stream = &init.streams[s.track_idx as usize];
        let mut pkt = Packet::new(s.track_idx, stream.time_base, data);
        pkt.pts = Some(s.pts());
        pkt.dts = Some(s.dts());
        pkt.duration = Some(s.duration());
        pkt.flags.keyframe = s.keyframe;
        pkt.flags.discard = s.discard;
        self.last_sdi = Some(s.sdi);
        Ok(Sampled::Packet(pkt))
    }

    /// With samples still queued: move the walk past boxes that are
    /// stepped over by their header (`mdat`, `free`, unknown ones), up
    /// to the next box that is read or the next boundary.
    fn skim(&mut self) {
        while !self.lost {
            if self.marks.front().is_some_and(|m| m.pos <= self.pos) {
                return;
            }
            let Some(head) = self.window.get(self.pos, 8) else {
                return;
            };
            let large = head[..4] == [0, 0, 0, 1];
            let head = if large {
                match self.window.get(self.pos, 16) {
                    Some(h) => h,
                    None => return,
                }
            } else {
                head
            };
            let Ok(Some(b)) = top_box(head) else {
                return;
            };
            if read_whole(&b.fourcc) {
                return;
            }
            self.step_over(&b);
        }
    }

    fn step_over(&mut self, b: &TopBox) {
        self.open_ended = b.total.is_none();
        self.pos = match b.total {
            Some(t) => self.pos.saturating_add(t),
            None => u64::MAX,
        };
    }

    /// Put in force the boundaries the walk has reached.
    fn apply_marks(&mut self) -> Result<()> {
        while self.marks.front().is_some_and(|m| m.pos <= self.pos) {
            let m = self.marks.pop_front().expect("front was there");
            match m.origin {
                Origin::Keep => {}
                Origin::Unknown => self.delta = None,
                Origin::At(offset) => self.delta = Some(offset.wrapping_sub(m.pos)),
            }
            if m.reset_times {
                self.next_dts.iter_mut().for_each(|t| *t = 0);
            }
            if let Some(init) = m.init {
                self.install(*init)?;
            }
        }
        Ok(())
    }

    /// Put a parsed `moov` in force.
    fn install(&mut self, mut state: InitState) -> Result<()> {
        if self.init.as_ref().is_some_and(|i| i.moov == state.moov) {
            return Ok(());
        }
        let mut resident = std::mem::take(&mut state.resident);
        let mut refused: Option<&str> = None;
        if !resident.is_empty() {
            match self.delta {
                Some(delta) => {
                    for s in &mut resident {
                        s.offset = s.offset.wrapping_sub(delta);
                    }
                    // `mdat` before `moov`: those bytes went by unread.
                    // (Nothing before the box being read is held.)
                    let held_from = self.window.start;
                    self.base = held_from;
                    if resident.iter().any(|s| s.size > 0 && s.offset < held_from) {
                        resident.clear();
                        refused = Some(
                            "MP4: the moov's samples lie before it in the input, which a \
                             forward-only read has let go; open the file with the seekable \
                             demuxer",
                        );
                    }
                }
                None => {
                    resident.clear();
                    refused = Some(
                        "MP4: the moov lists samples by offset in a resource whose position \
                         is not known",
                    );
                }
            }
        }
        self.next_dts = vec![0; state.tracks.len()];
        for s in &resident {
            let slot = &mut self.next_dts[s.track_idx as usize];
            *slot = (*slot).max(s.media_dts.saturating_add(s.duration()));
        }
        self.init = Some(state);
        self.records = FragmentRecords::default();
        self.fragment = None;
        self.generation += 1;
        self.events.push_back(FragmentEvent::StreamParams {
            generation: self.generation,
        });
        self.queue.extend(resident);
        match refused {
            Some(why) => Err(Error::unsupported(why)),
            None => Ok(()),
        }
    }

    /// With no sample queued: read the next top-level box.
    fn walk(&mut self, codecs: Option<&dyn CodecResolver>) -> Result<Step> {
        // A boundary behind the walk: the box that carried it there was
        // cut short by the end of its segment.
        if let Some(m) = self.marks.front()
            && m.pos < self.pos
        {
            let at = m.pos;
            if !self.open_ended && !self.lost {
                self.cut_short(at);
            }
            self.pos = at;
        }
        if self.marks.front().is_some_and(|m| m.pos == self.pos) {
            self.lost = false;
            self.open_ended = false;
            self.apply_marks()?;
            return Ok(Step::Again);
        }
        if self.lost {
            // Nothing to hold on to until the next boundary.
            self.pos = self.pos.max(self.window.write_pos);
            return Ok(Step::Starved);
        }
        let boundary = self.marks.front().map(|m| m.pos);
        // The box cannot be had whole before `boundary`: the segment
        // stopped inside it.
        let cut = |d: &mut Self, at: u64| {
            d.cut_short(at);
            d.pos = at;
            Ok(Step::Again)
        };
        let head_len = match self.window.get(self.pos, 4) {
            Some(h) if h == [0, 0, 0, 1] => 16,
            _ => 8,
        };
        let Some(head) = self.window.get(self.pos, head_len) else {
            return match boundary {
                Some(at) if at > self.pos => cut(self, at),
                _ => Ok(Step::Starved),
            };
        };
        let b = match top_box(head) {
            Ok(Some(b)) => b,
            Ok(None) => return Ok(Step::Starved),
            Err(e) => {
                self.lost = true;
                return Err(e);
            }
        };
        self.open_ended = false;
        if !read_whole(&b.fourcc) {
            self.step_over(&b);
            return Ok(Step::Again);
        }
        // To the end of the input: the end of the segment, when it is
        // known where that is.
        let total = match b.total {
            Some(t) => t,
            None => match boundary {
                Some(at) => at - self.pos,
                None if self.ended => self.window.write_pos.saturating_sub(self.pos),
                None => return Ok(Step::Starved),
            },
        };
        if total > self.max_box {
            if matches!(b.fourcc, FTYP | STYP) {
                self.step_over(&b);
                return Ok(Step::Again);
            }
            self.lost = true;
            return Err(Error::invalid(format!(
                "MP4: '{}' box of {total} bytes, more than the {} read whole",
                String::from_utf8_lossy(&b.fourcc),
                self.max_box
            )));
        }
        let Some(end) = self.pos.checked_add(total) else {
            self.lost = true;
            return Err(Error::invalid("MP4: box size overflows"));
        };
        if boundary.is_some_and(|at| at < end) {
            return cut(self, boundary.unwrap_or(end));
        }
        let Some(whole) = self.window.get(self.pos, total as usize) else {
            return Ok(Step::Starved);
        };
        let body = &whole[b.header_len as usize..];
        let at = self.pos;
        self.pos = end;
        // Positions in the resource where known, else in the stream.
        let shift = self.delta.unwrap_or(0);
        match b.fourcc {
            FTYP => {
                if self.major_brand.is_none() && body.len() >= 4 {
                    self.major_brand = Some([body[0], body[1], body[2], body[3]]);
                }
            }
            STYP => {}
            MOOV => {
                let known: &[Resolution] = self.init.as_ref().map_or(&[], |i| &i.resolutions);
                if self.init.as_ref().is_some_and(|i| i.moov == body) {
                    return Ok(Step::Again);
                }
                let state = match codecs {
                    Some(c) => build_init(body, c, known, self.max_samples),
                    None => build_init(body, &Replay(known), known, self.max_samples),
                }?;
                self.install(state)?;
            }
            MOOF => {
                let Some(init) = self.init.as_ref() else {
                    return Err(Error::invalid(
                        "MP4: movie fragment before any moov (the init segment comes first)",
                    ));
                };
                let brief = brief_moof(body);
                if self.delta.is_none() && brief.trafs.iter().any(|&(_, flags, _)| flags & 1 != 0) {
                    return Err(Error::unsupported(
                        "MP4: fragment addresses its data by absolute base_data_offset and the \
                         segment's position in its resource is not known (push_segment_at)",
                    ));
                }
                let parsed = parse_fragment(
                    body.to_vec(),
                    at.wrapping_add(shift),
                    at,
                    &init.tracks,
                    &init.streams,
                    &mut self.next_dts,
                    self.max_samples,
                )?;
                // Nothing before the box being read is held.
                let held_from = self.window.start;
                if parsed
                    .samples
                    .iter()
                    .any(|s| s.size > 0 && s.offset.wrapping_sub(shift) < held_from)
                {
                    return Err(Error::unsupported(
                        "MP4: fragment's sample data lies before its moof, which a forward-only \
                         read has let go",
                    ));
                }
                self.base = held_from;
                self.records = parsed.records;
                self.fragment = Some(parsed.info.clone());
                self.events.push_back(FragmentEvent::Fragment(parsed.info));
                self.queue.extend(parsed.samples.into_iter().map(|mut s| {
                    s.offset = s.offset.wrapping_sub(shift);
                    s
                }));
            }
            SIDX => {
                if let Ok(Some(r)) = parse_sidx(body, end.wrapping_add(shift)) {
                    self.events.push_back(FragmentEvent::Sidx(r));
                }
            }
            EMSG => {
                if let Ok(e) = parse_emsg_box(body) {
                    self.events.push_back(FragmentEvent::Emsg(e));
                }
            }
            PRFT => {
                if let Ok(Some(r)) = parse_prft(body) {
                    self.events.push_back(FragmentEvent::Prft(r));
                }
            }
            _ => {}
        }
        Ok(Step::Again)
    }

    /// What the movie fragments in `segment` (the bytes of a media
    /// segment, or any run of whole top-level boxes) hold, read
    /// against the streams in force without taking the bytes in:
    /// per `moof`, each track's first decode time, duration and sample
    /// count — enough to place a segment on a time line before (or
    /// without) reading its packets. A `moof` cut short by the end of
    /// `segment` is left out.
    ///
    /// Fragments without `tfdt` are timed as if `segment` came next.
    pub fn segment_info(&self, segment: &[u8]) -> Result<Vec<FragmentInfo>> {
        let init = self
            .init
            .as_ref()
            .ok_or_else(|| Error::invalid("MP4: no init segment yet"))?;
        let mut next_dts = self.next_dts.clone();
        let mut out = Vec::new();
        let mut at = 0usize;
        while let Some(b) = top_box(&segment[at..])? {
            let total = match b.total {
                Some(t) => usize::try_from(t).unwrap_or(usize::MAX),
                None => segment.len() - at,
            };
            let Some(end) = at.checked_add(total).filter(|&e| e <= segment.len()) else {
                break;
            };
            if b.fourcc == MOOF {
                if total as u64 > self.max_box {
                    return Err(Error::invalid("MP4: moof larger than the box size limit"));
                }
                let body = segment[at + b.header_len as usize..end].to_vec();
                let parsed = parse_fragment(
                    body,
                    at as u64,
                    at as u64,
                    &init.tracks,
                    &init.streams,
                    &mut next_dts,
                    self.max_samples,
                )?;
                out.push(parsed.info);
            }
            at = end;
        }
        Ok(out)
    }

    /// The streams of the init segment in force (empty before one
    /// arrived). They change when a new one takes over: see
    /// [`FragmentEvent::StreamParams`].
    pub fn streams(&self) -> &[StreamInfo] {
        self.init.as_ref().map_or(&[], |i| &i.streams)
    }

    /// Counts the init segments put in force: 0 before the first, 1
    /// with it, one more per change of streams. A caller that reads
    /// packets through [`Demuxer::next_packet`] compares it after each
    /// packet: when it moved, that packet is the first of the new
    /// streams.
    pub fn stream_params_generation(&self) -> u64 {
        self.generation
    }

    /// The `moof` whose packets are being read (the last one parsed).
    pub fn fragment(&self) -> Option<&FragmentInfo> {
        self.fragment.as_ref()
    }

    /// Stream position of the next top-level box the walk reads: bytes
    /// pushed so far, counted from the first.
    pub fn position(&self) -> u64 {
        self.pos.min(self.window.write_pos)
    }

    /// Bytes held: pushed, and not yet read out or stepped over.
    pub fn buffered_bytes(&self) -> usize {
        self.window.held()
    }

    /// How often a segment (or the input) stopped inside a box or
    /// before the end of a sample, and the rest was dropped.
    pub fn truncations(&self) -> u64 {
        self.truncations
    }

    /// The first `ftyp`'s major brand, once seen.
    pub fn major_brand(&self) -> Option<[u8; 4]> {
        self.major_brand
    }

    /// The `moov` in force carries an `mvex`.
    pub fn is_fragmented(&self) -> bool {
        self.init.as_ref().is_some_and(|i| i.fragmented)
    }

    /// The 1-based `sample_description_index` of the packet most
    /// recently handed out (`tfhd`, else `trex`: §8.8.7).
    pub fn sample_description_index_of_last_packet(&self) -> Option<u32> {
        self.last_sdi
    }

    /// `pssh` boxes of the `moov` in force (ISO/IEC 23001-7 §8.1).
    pub fn psshes(&self) -> &[PsshBox] {
        self.init.as_ref().map_or(&[], |i| &i.psshes)
    }

    /// PIFF `uuid` protection headers of the `moov` in force.
    pub fn piff_psshes(&self) -> &[PsshBox] {
        self.init.as_ref().map_or(&[], |i| &i.piff_psshes)
    }

    /// Per stream, the PIFF `uuid` track encryption defaults.
    pub fn piff_tencs(&self) -> &[Option<PiffTencBox>] {
        self.init.as_ref().map_or(&[], |i| &i.piff_tencs)
    }

    /// `senc` records (ISO/IEC 23001-7 §7.2) of the fragment whose
    /// packets are being read: per-sample IVs and subsample maps, in
    /// the fragment's decode order per track. Replaced by the next
    /// `moof`. Decryption stays the caller's, as with
    /// [`Mp4Demuxer::senc_records`](super::Mp4Demuxer::senc_records).
    pub fn fragment_senc_records(&self) -> &[SencRecord] {
        &self.records.senc
    }

    /// `saiz` / `saio` records (§8.7.8–9) of the current fragment.
    pub fn fragment_sai_records(&self) -> &[SaiRecord] {
        &self.records.sai
    }

    /// `pssh` boxes inside the current fragment's `moof`.
    pub fn fragment_psshes(&self) -> &[MoofPsshRecord] {
        &self.records.psshes
    }

    /// `sgpd` / `sbgp` / `csgp` boxes (§8.9) of the current fragment.
    pub fn fragment_sample_groups(&self) -> &[TrafSampleGroupRecord] {
        &self.records.sample_groups
    }

    /// PIFF `uuid` sample encryption records of the current fragment.
    pub fn fragment_piff_senc_records(&self) -> &[PiffSencRecord] {
        &self.records.piff_senc
    }

    /// PIFF `uuid` protection headers inside the current `moof`.
    pub fn fragment_piff_psshes(&self) -> &[MoofPsshRecord] {
        &self.records.piff_psshes
    }

    /// Empty-time track fragments (§8.8.7.1 `duration-is-empty`) of
    /// the current `moof`.
    pub fn fragment_empty_durations(&self) -> &[EmptyDurationRecord] {
        &self.records.empty_durations
    }
}

impl Demuxer for FragmentDemuxer {
    fn format_name(&self) -> &str {
        "mp4"
    }

    fn streams(&self) -> &[StreamInfo] {
        FragmentDemuxer::streams(self)
    }

    /// The next packet. [`Error::NeedMore`] when what was pushed is
    /// used up and there is no reader to ask (or it would block);
    /// [`Error::Eof`] at the end.
    fn next_packet(&mut self) -> Result<Packet> {
        loop {
            match self.next_event()? {
                FragmentEvent::Packet(p) => return Ok(p),
                _ => continue,
            }
        }
    }

    fn metadata(&self) -> &[(String, String)] {
        self.init.as_ref().map_or(&[], |i| &i.metadata)
    }

    fn attached_pictures(&self) -> &[AttachedPicture] {
        self.init.as_ref().map_or(&[], |i| &i.pictures)
    }

    fn duration_micros(&self) -> Option<i64> {
        self.init
            .as_ref()
            .map(|i| i.duration_micros)
            .filter(|&d| d > 0)
    }
}

/// Open an input as a stream of movie fragments, read forwards only:
/// [`FragmentDemuxer::from_reader`] behind the registry's signature.
/// Registered as the `dash` and `cmaf` demuxers. The input is never
/// sought, so a [`ReadSeek`] whose `seek` fails will do.
pub fn open_streaming(
    input: Box<dyn ReadSeek>,
    codecs: &dyn CodecResolver,
) -> Result<Box<dyn Demuxer>> {
    Ok(Box::new(FragmentDemuxer::from_reader(
        Box::new(ForwardOnly(input)),
        codecs,
    )?))
}
