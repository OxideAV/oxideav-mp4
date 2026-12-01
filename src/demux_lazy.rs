//! Sample tables read on demand.
//!
//! A movie whose samples all sit in its sample tables (no movie
//! fragments) and whose tables are regular — every chunk named once,
//! in file order — is not expanded into a record per sample at `open`.
//! The demuxer keeps the tables as parsed (run-length where the file
//! is) and one [`SampleWalk`] per track, and merges the tracks into
//! file order a packet at a time. A seek places every walk by table
//! arithmetic: the time-to-sample runs give the sample at a time, the
//! sample-to-chunk runs its chunk, the chunk offsets and sizes where it
//! lies.
//!
//! What `open` costs is then the size of the tables, not the number of
//! samples: memory is the tables themselves (4 bytes a sample of
//! varying size, 8 or 12 a run), and time is one pass over the runs.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use oxideav_core::Result;

use super::{RunCursor, SampleRef, SampleWalk, SyncCursor, Track, VideoTiming, groups_pcm_frames};

/// True when `t`'s tables can be walked in file order as they stand
/// and addressed by sample number: sync samples ascending,
/// sample-to-chunk runs that start at chunk 1, name ascending chunks
/// the offset table holds and place every sample, and chunks that
/// follow one another in the file without overlapping (so the track's
/// decode order is its file order). Anything else is expanded the long
/// way, where the walk's handling of irregular tables applies.
///
/// One pass over the sizes; nothing is allocated.
pub(super) fn addressable(t: &Track) -> bool {
    let n = t.stsz.len() as u64;
    if n == 0 {
        return true;
    }
    if n > u64::from(u32::MAX) || !t.stss.is_sorted() {
        return false;
    }
    let chunks = t.chunk_offsets.len() as u64;
    let uniform = t.stsz.uniform().map(u64::from);
    // Number of the next sample to place, and the end of the chunk
    // before the one being looked at.
    let mut sample: u64 = 0;
    let mut floor: u64 = 0;
    for (k, &(first, spc, _)) in t.stsc.iter().enumerate() {
        let first = u64::from(first);
        if spc == 0 || first > chunks || (k == 0 && first != 1) {
            return false;
        }
        let end = match t.stsc.get(k + 1) {
            Some(next) if u64::from(next.0) <= first => return false,
            Some(next) => u64::from(next.0).min(chunks + 1),
            None => chunks + 1,
        };
        let per_chunk = u64::from(spc).min(n);
        for chunk in first..end {
            if sample >= n {
                return true;
            }
            let start = t.chunk_offsets[chunk as usize - 1];
            if start < floor {
                return false;
            }
            let take = per_chunk.min(n - sample);
            let bytes = match uniform {
                Some(size) => take.saturating_mul(size),
                None => (sample..sample + take)
                    .map(|q| u64::from(t.stsz.get(q as usize)))
                    .sum(),
            };
            floor = start.saturating_add(bytes);
            sample += take;
        }
    }
    sample >= n
}

/// What addressing a track's samples by number takes beyond the
/// tables: where each run-length run starts.
#[derive(Debug, Default)]
struct TableIndex {
    /// Per `stsc` entry: the number of its first sample.
    entry_first: Vec<u64>,
    /// Per `stts` run: samples and media time up to the end of the run.
    stts_end: Vec<(u64, i64)>,
    /// Per `ctts` run: samples up to the end of the run.
    ctts_end: Vec<u64>,
    /// Bytes of the samples before every [`SIZE_STRIDE`]-th one, for a
    /// track whose samples vary in size.
    bytes_before: Vec<u64>,
}

/// Samples between two entries of [`TableIndex::bytes_before`].
const SIZE_STRIDE: usize = 256;

impl TableIndex {
    fn new(t: &Track) -> Self {
        let n = t.stsz.len() as u64;
        let chunks = t.chunk_offsets.len() as u64;
        let mut entry_first = Vec::with_capacity(t.stsc.len());
        let mut at: u64 = 0;
        for (k, &(first, spc, _)) in t.stsc.iter().enumerate() {
            entry_first.push(at);
            let end = t.stsc.get(k + 1).map_or(chunks + 1, |e| u64::from(e.0));
            let span = end.saturating_sub(u64::from(first));
            at = at.saturating_add(span.saturating_mul(u64::from(spc).min(n)));
        }
        let mut stts_end = Vec::with_capacity(t.stts.len());
        let (mut samples, mut time) = (0u64, 0i64);
        for &(count, delta) in &t.stts {
            samples += u64::from(count);
            time = time.saturating_add(i64::from(count).saturating_mul(i64::from(delta)));
            stts_end.push((samples, time));
        }
        let mut ctts_end = Vec::with_capacity(t.ctts.len());
        let mut samples = 0u64;
        for &(count, _) in &t.ctts {
            samples += u64::from(count);
            ctts_end.push(samples);
        }
        let mut bytes_before = Vec::new();
        if let super::SampleSizes::Table(sizes) = &t.stsz {
            bytes_before.reserve(sizes.len() / SIZE_STRIDE + 1);
            let mut total = 0u64;
            for block in sizes.chunks(SIZE_STRIDE) {
                bytes_before.push(total);
                total += block.iter().map(|&s| u64::from(s)).sum::<u64>();
            }
        }
        Self {
            entry_first,
            stts_end,
            ctts_end,
            bytes_before,
        }
    }

    /// Bytes of the table samples before sample `m`.
    fn bytes_to(&self, t: &Track, m: u64) -> u64 {
        match &t.stsz {
            super::SampleSizes::Uniform { size, .. } => m.saturating_mul(u64::from(*size)),
            super::SampleSizes::Table(sizes) => {
                let m = (m as usize).min(sizes.len());
                let block = m / SIZE_STRIDE;
                let base = self.bytes_before.get(block).copied().unwrap_or(0);
                sizes[(block * SIZE_STRIDE).min(m)..m]
                    .iter()
                    .fold(base, |at, &s| at + u64::from(s))
            }
        }
    }

    /// File offset of table sample `m`, which lies in the chunk
    /// (1-based `chunk`) whose first sample is `start`.
    fn offset_in_chunk(&self, t: &Track, chunk: u64, start: u64, m: u64) -> u64 {
        t.chunk_offsets[chunk as usize - 1]
            .saturating_add(self.bytes_to(t, m) - self.bytes_to(t, start))
    }

    /// Decode time and duration of table sample `m`, and the `stts`
    /// cursor standing in front of it.
    fn time_at(&self, t: &Track, m: u64) -> (i64, u32, RunCursor<u32>) {
        let r = self.stts_end.partition_point(|&(end, _)| end <= m);
        let (before, time) = match r.checked_sub(1) {
            Some(p) => self.stts_end[p],
            None => (0, 0),
        };
        match t.stts.get(r) {
            Some(&(count, delta)) => {
                let consumed = m - before;
                let dts = time.saturating_add((consumed as i64).saturating_mul(i64::from(delta)));
                let cursor = RunCursor {
                    run: r + 1,
                    left: count - consumed as u32,
                    value: Some(delta),
                };
                (dts, delta, cursor)
            }
            // Past the end of the runs every delta is zero.
            None => (
                time,
                0,
                RunCursor {
                    run: t.stts.len(),
                    left: 0,
                    value: None,
                },
            ),
        }
    }

    /// The `ctts` cursor standing in front of table sample `m`.
    fn offset_cursor(&self, t: &Track, m: u64) -> RunCursor<i32> {
        let r = self.ctts_end.partition_point(|&end| end <= m);
        let before = r.checked_sub(1).map_or(0, |p| self.ctts_end[p]);
        match t.ctts.get(r) {
            Some(&(count, offset)) => RunCursor {
                run: r + 1,
                left: count - (m - before) as u32,
                value: Some(offset),
            },
            None => RunCursor {
                run: t.ctts.len(),
                left: 0,
                value: None,
            },
        }
    }

    /// The `stsc` entry of 1-based chunk `chunk`, the chunk's first
    /// sample and its sample count.
    fn chunk(&self, t: &Track, chunk: u64) -> (usize, u64, u32) {
        let e = t
            .stsc
            .partition_point(|&(first, _, _)| u64::from(first) <= chunk)
            .saturating_sub(1);
        let (first, spc, _) = t.stsc[e];
        let spc = spc.min(u32::try_from(t.stsz.len()).unwrap_or(u32::MAX));
        let start = self.entry_first[e]
            .saturating_add((chunk - u64::from(first)).saturating_mul(u64::from(spc)));
        (e, start, spc)
    }

    /// The 1-based chunk holding table sample `m`.
    fn chunk_of(&self, t: &Track, m: u64) -> u64 {
        let e = self
            .entry_first
            .partition_point(|&first| first <= m)
            .saturating_sub(1);
        let (first, spc, _) = t.stsc[e];
        let spc = u64::from(spc).min(t.stsz.len() as u64).max(1);
        u64::from(first) + (m - self.entry_first[e]) / spc
    }

    /// Stand `walk` in front of table sample `m` (`m == n`: at the
    /// end), which must be the first sample of a packet.
    fn place(&self, t: &Track, walk: &mut SampleWalk, m: u64) {
        let n = t.stsz.len() as u64;
        let m = m.min(n);
        let (dts, _, stts) = self.time_at(t, m);
        walk.i = m as usize;
        walk.media_dts = dts;
        walk.stts = stts;
        walk.ctts = self.offset_cursor(t, m);
        walk.sync = match &walk.sync {
            SyncCursor::Ascending(_) => {
                SyncCursor::Ascending(t.stss.partition_point(|&s| u64::from(s) <= m))
            }
            other => other.clone(),
        };
        walk.leftover_at = None;
        if m >= n {
            walk.left = 0;
            return;
        }
        let chunk = self.chunk_of(t, m);
        let (e, start, spc) = self.chunk(t, chunk);
        let within = m - start;
        let offset = self.offset_in_chunk(t, chunk, start, m);
        walk.entry = e;
        walk.entered = true;
        walk.sdi = t.stsc[e].2;
        walk.last_placed = Some((chunk as usize, walk.sdi));
        walk.offset = offset;
        walk.left = spc - within as u32;
        match u32::try_from(chunk + 1) {
            Ok(next) => {
                walk.chunk = next;
                walk.chunk_wrapped = false;
            }
            Err(_) => walk.chunk_wrapped = true,
        }
    }

    /// Stand `walk` in front of the packet that holds table sample
    /// `m`. Uncompressed audio is delivered several table samples to a
    /// packet, cut from the start of each chunk: such a walk is placed
    /// at the chunk start and stepped to the packet.
    fn place_packet(&self, t: &Track, walk: &mut SampleWalk, m: u64) -> Result<()> {
        let n = t.stsz.len() as u64;
        if walk.group <= 1 || m >= n {
            self.place(t, walk, m);
            return Ok(());
        }
        let chunk = self.chunk_of(t, m);
        let (_, start, _) = self.chunk(t, chunk);
        self.place(t, walk, start);
        loop {
            let before = walk.clone();
            if walk.peek_offset(t)?.is_none() {
                break;
            }
            walk.emit(t, 0);
            if walk.i as u64 > m {
                *walk = before;
                break;
            }
        }
        Ok(())
    }

    /// Stand `walk` in front of its first packet at or after file
    /// offset `at` (`strictly`: after it).
    fn place_at_offset(
        &self,
        t: &Track,
        walk: &mut SampleWalk,
        at: u64,
        strictly: bool,
    ) -> Result<()> {
        let n = t.stsz.len() as u64;
        let behind = |offset: u64| if strictly { offset <= at } else { offset < at };
        // The last chunk that starts behind the offset may reach past
        // it; every chunk before it lies behind, every one after ahead.
        // Only the chunks that hold samples count: the offset table
        // may go on past them, with offsets that mean nothing.
        if n == 0 {
            self.place(t, walk, 0);
            return Ok(());
        }
        let used = (self.chunk_of(t, n - 1) as usize).min(t.chunk_offsets.len());
        let chunk = t.chunk_offsets[..used].partition_point(|&o| behind(o)) as u64;
        if chunk == 0 {
            self.place(t, walk, 0);
            return Ok(());
        }
        let (_, start, spc) = self.chunk(t, chunk);
        if start >= n {
            self.place(t, walk, n);
            return Ok(());
        }
        let end = start.saturating_add(u64::from(spc)).min(n);
        if walk.group > 1 {
            self.place(t, walk, start);
            while (walk.i as u64) < end {
                match walk.peek_offset(t)? {
                    Some(offset) if behind(offset) => {
                        walk.emit(t, 0);
                    }
                    _ => break,
                }
            }
            return Ok(());
        }
        // The first sample of the chunk that is not behind the offset
        // (offsets ascend within a chunk).
        let (mut lo, mut hi) = (start, end);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if behind(self.offset_in_chunk(t, chunk, start, mid)) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        self.place(t, walk, lo);
        Ok(())
    }
}

/// A stream's sync packets, for seeking: found by walking the track
/// once, on its first seek.
#[derive(Debug, Default)]
struct SyncTimes {
    /// `(presentation time, first table sample)`, ascending.
    by_pts: Vec<(i64, u32)>,
    /// First table sample of every packet (`all`) or of every sync
    /// packet, ascending.
    starts: Vec<u32>,
    /// `starts` lists every packet (a track whose packets are several
    /// table samples each).
    all: bool,
}

/// One track walked on its own, in decode order.
pub(super) struct TrackWalk<'a> {
    t: &'a Track,
    walk: SampleWalk,
    seq: u64,
}

impl<'a> TrackWalk<'a> {
    pub(super) fn new(t: &'a Track, track_idx: u32) -> Self {
        Self {
            t,
            walk: SampleWalk::new(t, track_idx),
            seq: 0,
        }
    }
}

impl Iterator for TrackWalk<'_> {
    type Item = SampleRef;

    fn next(&mut self) -> Option<SampleRef> {
        self.walk.peek_offset(self.t).ok()??;
        let s = self.walk.emit(self.t, self.seq);
        self.seq += 1;
        Some(s)
    }
}

/// The samples of a movie, read from its tables as they are asked for.
pub(super) struct LazyTables {
    tracks: Vec<Track>,
    walks: Vec<SampleWalk>,
    /// `(offset of the track's next sample, track)` of every track but
    /// `current`.
    heads: BinaryHeap<Reverse<(u64, usize)>>,
    /// The track being read while it remains the lowest in the file,
    /// and the offset of its next sample.
    current: Option<(usize, u64)>,
    /// Samples handed out.
    seq: u64,
    /// Built on the first seek.
    index: Vec<TableIndex>,
    sync: Vec<Option<SyncTimes>>,
}

impl LazyTables {
    /// `None` when a track's tables have to be expanded instead.
    pub(super) fn new(tracks: Vec<Track>) -> std::result::Result<Self, Vec<Track>> {
        if !tracks.iter().all(addressable) {
            return Err(tracks);
        }
        let walks: Vec<SampleWalk> = tracks
            .iter()
            .enumerate()
            .map(|(i, t)| SampleWalk::new(t, i as u32))
            .collect();
        let mut out = Self {
            sync: tracks.iter().map(|_| None).collect(),
            tracks,
            walks,
            heads: BinaryHeap::new(),
            current: None,
            seq: 0,
            index: Vec::new(),
        };
        if out.rebuild_heads().is_err() {
            return Err(out.tracks);
        }
        Ok(out)
    }

    fn rebuild_heads(&mut self) -> Result<()> {
        self.heads.clear();
        self.current = None;
        for (i, (w, t)) in self.walks.iter_mut().zip(&self.tracks).enumerate() {
            if let Some(offset) = w.peek_offset(t)? {
                self.heads.push(Reverse((offset, i)));
            }
        }
        Ok(())
    }

    /// The next sample in file order — by offset, then track, then
    /// decode order — or `None` at the end.
    pub(super) fn next(&mut self) -> Result<Option<SampleRef>> {
        let (i, at) = match self.current.take() {
            Some(c) => c,
            None => match self.heads.pop() {
                Some(Reverse((offset, i))) => (i, offset),
                None => return Ok(None),
            },
        };
        let t = &self.tracks[i];
        let w = &mut self.walks[i];
        let s = w.emit(t, self.seq);
        self.seq += 1;
        if let Some(next) = w.peek_offset(t)? {
            // Stay on this track while it remains the lowest: a run of
            // one track's samples costs no heap traffic.
            let stays = self
                .heads
                .peek()
                .is_none_or(|&Reverse(other)| (next, i) < other);
            if stays && next >= at {
                self.current = Some((i, next));
            } else {
                self.heads.push(Reverse((next, i)));
            }
        }
        Ok(Some(s))
    }

    /// One track's samples in decode order, from the start.
    pub(super) fn track(&self, stream: usize) -> Option<TrackWalk<'_>> {
        self.tracks
            .get(stream)
            .map(|t| TrackWalk::new(t, stream as u32))
    }

    fn sync_times(&mut self, stream: usize) -> &SyncTimes {
        let t = &self.tracks[stream];
        let all = self.walks[stream].group > 1;
        self.sync[stream].get_or_insert_with(|| {
            let mut by_pts = Vec::new();
            let mut starts = Vec::new();
            let mut walk = SampleWalk::new(t, stream as u32);
            while let Ok(Some(_)) = walk.peek_offset(t) {
                let start = walk.i as u32;
                let s = walk.emit(t, 0);
                if s.keyframe {
                    by_pts.push((s.pts(), start));
                }
                if s.keyframe || all {
                    starts.push(start);
                }
            }
            if !by_pts.is_sorted() {
                by_pts.sort_unstable();
            }
            SyncTimes {
                by_pts,
                starts,
                all,
            }
        })
    }

    /// Presentation time of table sample `m` of a track without
    /// composition offsets.
    fn pts_at(&self, stream: usize, m: u64) -> i64 {
        let t = &self.tracks[stream];
        let (dts, duration, _) = self.index[stream].time_at(t, m);
        let (shift, _) = t.elst_timeline.delta_for_span(dts, i64::from(duration));
        dts.saturating_add(shift)
    }

    /// Position every track so that the next samples are those from
    /// `stream`'s last sync packet presented at or before `pts` on —
    /// moved back by a negative `roll` distance (in packets), then to
    /// the sync packet at or before that. Returns the presentation
    /// time of the packet landed on, `None` when the stream has no
    /// sync packet.
    pub(super) fn seek(
        &mut self,
        stream: usize,
        pts: i64,
        roll: Option<i16>,
    ) -> Result<Option<i64>> {
        if self.index.is_empty() {
            self.index = self.tracks.iter().map(TableIndex::new).collect();
        }
        let t = &self.tracks[stream];
        let n = t.stsz.len() as u64;
        let steps = roll.filter(|&d| d < 0).map(|d| u64::from(d.unsigned_abs()));
        // A track of single-sample packets that are all sync samples
        // and presented in decode order: the time-to-sample runs
        // answer directly.
        let direct = t.stss.is_empty() && t.ctts.is_empty() && self.walks[stream].group <= 1;
        let landing = if direct {
            if n == 0 {
                return Ok(None);
            }
            let (mut lo, mut hi) = (0u64, n);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if self.pts_at(stream, mid) <= pts {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let at = lo.saturating_sub(1);
            at.saturating_sub(steps.unwrap_or(0))
        } else {
            let times = self.sync_times(stream);
            let Some(&first) = times.starts.first() else {
                return Ok(None);
            };
            // Last sync packet at or before the target; equal
            // presentation times resolve to the later one.
            let k = times.by_pts.partition_point(|&(p, _)| p <= pts);
            let cursor = match k.checked_sub(1) {
                Some(k) => times.by_pts[k].1,
                None => first,
            };
            match steps {
                None => u64::from(cursor),
                Some(steps) if times.all => {
                    // Every packet is listed: step back packet by packet.
                    let p = times
                        .starts
                        .partition_point(|&s| s <= cursor)
                        .saturating_sub(1);
                    u64::from(times.starts[p.saturating_sub(steps as usize)])
                }
                Some(steps) => {
                    // Single-sample packets: step back sample by
                    // sample, then to the sync sample at or before.
                    let at = u64::from(cursor).saturating_sub(steps);
                    let k = times.starts.partition_point(|&s| u64::from(s) <= at);
                    match k.checked_sub(1) {
                        Some(k) => u64::from(times.starts[k]),
                        None => u64::from(cursor),
                    }
                }
            }
        };
        let index = &self.index[stream];
        let t = &self.tracks[stream];
        index.place_packet(t, &mut self.walks[stream], landing)?;
        let Some(at) = self.walks[stream].peek_offset(t)? else {
            return Ok(None);
        };
        let landed = self.walks[stream].clone().emit(t, 0).pts();
        for (j, (w, t)) in self.walks.iter_mut().zip(&self.tracks).enumerate() {
            if j != stream {
                self.index[j].place_at_offset(t, w, at, j < stream)?;
            }
        }
        self.rebuild_heads()?;
        Ok(Some(landed))
    }
}

/// The presentation time of a track's first presented packet (the
/// smallest among the packets the edit list presents) and the end of
/// its media timeline, without expanding the track.
pub(super) fn first_presented_and_end(t: &Track, track_idx: u32) -> (Option<i64>, i64) {
    // Later samples decode no earlier, so none can be presented before
    // its decode time plus the smallest composition offset, mapped by
    // an edit list whose shifts do not decrease along the media.
    let covered: u64 = t.ctts.iter().map(|&(count, _)| u64::from(count)).sum();
    let mut least = t.ctts.iter().map(|&(_, o)| i64::from(o)).min().unwrap_or(0);
    if covered < t.stsz.len() as u64 {
        least = least.min(0);
    }
    let mut first: Option<i64> = None;
    let mut walk = SampleWalk::new(t, track_idx);
    while let Ok(Some(_)) = walk.peek_offset(t) {
        if let Some(best) = first {
            let bound = walk.media_dts.saturating_add(least);
            let (shift, _) = t.elst_timeline.delta_for_span(bound, 0);
            if bound.saturating_add(shift) >= best {
                break;
            }
        }
        let s = walk.emit(t, 0);
        if !s.discard && first.is_none_or(|p| s.pts() < p) {
            first = Some(s.pts());
        }
    }
    // The end of the last sample: the sum of the deltas of the samples
    // the size table holds (zero past the end of the runs).
    let mut left = t.stsz.len() as u64;
    let mut end: i64 = 0;
    for &(count, delta) in &t.stts {
        let take = u64::from(count).min(left);
        end = end.saturating_add((take as i64).saturating_mul(i64::from(delta)));
        left -= take;
        if left == 0 {
            break;
        }
    }
    (first, end)
}

/// The durations of a track's first `m` table samples, run by run:
/// the time-to-sample runs cut off at `m`, and a zero run for the
/// samples past their end.
fn duration_runs(t: &Track, m: u64) -> impl Iterator<Item = (u64, u32)> + '_ {
    let mut left = m;
    let mut runs = t.stts.iter();
    std::iter::from_fn(move || {
        while left > 0 {
            match runs.next() {
                Some(&(count, delta)) => {
                    let take = u64::from(count).min(left);
                    left -= take;
                    if take > 0 {
                        return Some((take, delta));
                    }
                }
                None => {
                    let take = left;
                    left = 0;
                    return Some((take, 0));
                }
            }
        }
        None
    })
}

/// Over a track's packets: `(count, first duration, sum, packets whose
/// duration differs from the first, last duration)`.
pub(super) fn duration_tally(t: &Track, track_idx: u32) -> (u64, u64, u64, u64, u64) {
    let mut acc = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut add = |count: u64, d: u64| {
        if count == 0 {
            return;
        }
        if acc.0 == 0 {
            acc.1 = d;
        }
        acc.0 += count;
        acc.2 = acc.2.saturating_add(count.saturating_mul(d));
        if d != acc.1 {
            acc.3 += count;
        }
        acc.4 = d;
    };
    if groups_pcm_frames(t) {
        // Packets of several table samples: their durations are the
        // walk's to state.
        for s in TrackWalk::new(t, track_idx) {
            add(1, u64::from(s.duration));
        }
    } else {
        for (count, delta) in duration_runs(t, t.stsz.len() as u64) {
            add(count, u64::from(delta));
        }
    }
    acc
}

/// [`VideoTiming`] of a track read from its tables. Where the edit
/// list shifts every sample alike, decode order is time order: the
/// first sample is the first decoded, the last the last, and the runs
/// say whether the others share a duration.
pub(super) fn video_timing(t: &Track, track_idx: u32, frame: bool) -> Option<VideoTiming> {
    let samples = || TrackWalk::new(t, track_idx);
    let uniform_shift = !t.elst_timeline.mapped || t.elst_timeline.segments.len() <= 1;
    if !uniform_shift || groups_pcm_frames(t) {
        return VideoTiming::of(samples, frame);
    }
    let first = samples().next()?;
    let n = t.stsz.len() as u64;
    let mut delta = None;
    if frame {
        // Every sample but the last; a lone sample counts.
        for (_, d) in duration_runs(t, n.saturating_sub(1).max(1)) {
            match delta {
                None => delta = Some(i64::from(d)),
                Some(seen) if seen == i64::from(d) => {}
                Some(_) => {
                    delta = None;
                    break;
                }
            }
        }
    }
    Some(VideoTiming {
        first,
        frame: delta,
    })
}
