//! Muxer configuration for the MP4 / ISOBMFF writer.
//!
//! The default [`Mp4MuxerOptions`] matches what `muxer::open` has always done:
//! major brand `mp42`, no faststart, no fragmentation. Three convenience
//! presets are provided via [`BrandPreset`] for the common `mp4`, `mov`, and
//! `ismv` registry entries; a `Custom` variant lets callers supply any
//! major + compatible brand list directly.
//!
//! Setting [`Mp4MuxerOptions::fragmented`] to `Some(...)` switches the muxer
//! into fragmented-MP4 mode (DASH / HLS / Smooth-Streaming / CMAF output).

/// Brand preset controlling the `ftyp` box written at the start of the file.
///
/// The four-byte codes follow ISO/IEC 14496-12 and the de-facto QuickTime /
/// Smooth Streaming conventions:
///
/// * [`Mp4`](BrandPreset::Mp4): `mp42` / `isom mp42 mp41 iso2`
/// * [`Mov`](BrandPreset::Mov): `qt  ` / `qt  `
/// * [`Ismv`](BrandPreset::Ismv): `iso4` / `iso4 piff iso6 isml`
/// * [`M4a`](BrandPreset::M4a): `M4A ` / `M4A mp42 isom`
/// * [`Custom`](BrandPreset::Custom): caller-supplied major + compatible list
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum BrandPreset {
    /// Standard MP4 — `major=mp42`, compatible=`isom mp42 mp41 iso2`.
    Mp4,
    /// Apple QuickTime — `major=qt  `, compatible=`qt  `.
    Mov,
    /// Microsoft Smooth Streaming / ISMV — `major=iso4`, compatible=`iso4 piff iso6 isml`.
    Ismv,
    /// MPEG-4 audio file (`.m4a`) — `major=M4A `, compatible=`M4A mp42
    /// isom`. Some readers consult the `iTunSMPB` gapless item
    /// ([`TrackGapless`]) only in a file of this major brand.
    M4a,
    /// Custom brand with an explicit major + compatible list.
    Custom {
        major: [u8; 4],
        compatible: Vec<[u8; 4]>,
    },
}

impl BrandPreset {
    /// Return the major brand for this preset.
    pub fn major_brand(&self) -> [u8; 4] {
        match self {
            BrandPreset::Mp4 => *b"mp42",
            BrandPreset::Mov => *b"qt  ",
            BrandPreset::Ismv => *b"iso4",
            BrandPreset::M4a => *b"M4A ",
            BrandPreset::Custom { major, .. } => *major,
        }
    }

    /// Return the list of compatible brands for this preset.
    pub fn compatible_brands(&self) -> Vec<[u8; 4]> {
        match self {
            BrandPreset::Mp4 => vec![*b"isom", *b"mp42", *b"mp41", *b"iso2"],
            BrandPreset::Mov => vec![*b"qt  "],
            BrandPreset::Ismv => vec![*b"iso4", *b"piff", *b"iso6", *b"isml"],
            BrandPreset::M4a => vec![*b"M4A ", *b"mp42", *b"isom"],
            BrandPreset::Custom { compatible, .. } => compatible.clone(),
        }
    }
}

/// Cadence policy controlling when the fragmented muxer emits a `moof+mdat`
/// pair (one segment / fragment per flush).
///
/// In a true CMAF / DASH `init+seg*` workflow each `moof+mdat` becomes one
/// addressable HTTP range; the cadence picks how big each one is.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum FragmentCadence {
    /// Flush whenever the running fragment duration of the *first* track
    /// (typically video) reaches `seconds`. Falls back to per-track total
    /// when there is no first track. Compressed audio samples are tiny
    /// (~20 ms each) so picking 2..6 s yields reasonable fragment sizes.
    EverySeconds(f64),
    /// Flush at every keyframe of the *first* track (typically video). The
    /// run before the first keyframe is held until one arrives. Audio-only
    /// inputs (every audio sample is a keyframe) effectively get one
    /// fragment per audio sample with this — pair with seconds/N for
    /// audio-only output.
    EveryKeyframe,
    /// Flush every `n` packets of the first track. Useful for testing
    /// (predictable cadence without timing dependence).
    EveryNPackets(u32),
}

/// Fragmented-MP4 muxer options.
///
/// When [`Mp4MuxerOptions::fragmented`] is `Some(FragmentedOptions { .. })`,
/// the muxer writes the file as
///
/// ```text
/// ftyp
/// moov                    (mvex+trex; no media samples in moov)
/// sidx?                   (one per fragment, references the next moof+mdat)
/// styp? + moof + mdat     (per fragment, repeated)
/// sidx? + styp? + moof + mdat
/// ...
/// mfra?                   (at end: per-track tfra + mfro size trailer)
/// ```
///
/// matching ISO/IEC 14496-12 §8.8 (Movie Fragments) + §8.16 (sidx) + §8.8.10
/// (mfra) + DASH-IF Interop guidelines for `styp` brands.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct FragmentedOptions {
    /// When to flush a fragment; see [`FragmentCadence`].
    pub cadence: FragmentCadence,
    /// Emit a `styp` SegmentTypeBox before each `moof+mdat` pair (CMAF
    /// segment marker). When `None`, no `styp` is written and the file is
    /// a plain fragmented ISOBMFF (still valid for any DASH parser, but
    /// not a CMAF-conformant addressable segment).
    ///
    /// DASH-IF Interop §6.2 recommends `styp(major=msdh, compat=msdh msix)`
    /// for an indexed media segment, or `cmfs` / `cmff` for CMAF brand
    /// signalling. The default `Some(BrandPreset::Custom { major: msdh,
    /// compatible: [msdh, msix] })` is the broadly-interop choice.
    pub styp: Option<BrandPreset>,
    /// Emit `sidx` (SegmentIndexBox §8.16.3) before each `moof+mdat` and
    /// an `mfra` (MovieFragmentRandomAccessBox §8.8.10) trailer with
    /// per-track `tfra` random-access tables + the size-of-mfra `mfro`
    /// at end of file. Required for the DASH on-demand profile (single
    /// file with embedded byte-range index) and for fast random-access
    /// without scanning every moof. Default `true`.
    ///
    /// The emitted `sidx` is a single-entry index covering the immediately-
    /// following moof+mdat (the simplest legal form per §8.16.3); a
    /// multi-segment top-level sidx can be layered on by an outer
    /// segmenter if needed.
    pub emit_random_access_indexes: bool,
    /// Per-level assignment entries for a `leva` (LevelAssignmentBox,
    /// ISO/IEC 14496-12 §8.8.13) emitted inside the init `mvex`.
    ///
    /// When non-empty, the muxer writes one `leva` after the `trex` boxes
    /// in `mvex`, advertising how the file's content is partitioned into
    /// **levels** for partial-subsegment fetch. Each entry is a
    /// [`demux::LevaEntry`](crate::demux::LevaEntry) (`track_id` +
    /// `padding_flag` + `assignment_type` + the type-specific tail). The
    /// level *order* in this slice is the level *number* a sibling `ssix`
    /// SubsegmentIndexBox refers to (§8.16.4.2).
    ///
    /// The §8.8.13.3 conformance constraints (`level_count ≥ 2`, the
    /// "zero or more of type 2/3 then zero or more of exactly one type"
    /// ordering rule) are the caller's responsibility; the muxer
    /// serialises whatever is supplied verbatim. Empty by default — most
    /// fragmented files don't declare levels.
    pub levels: Vec<crate::demux::LevaEntry>,
    /// Emit an `ssix` (SubsegmentIndexBox, ISO/IEC 14496-12 §8.16.4)
    /// immediately after each per-fragment `sidx`, partitioning the
    /// fragment's single referenced subsegment into two level byte ranges
    /// for partial-subsegment fetch (§8.16.4.1).
    ///
    /// Requires `emit_random_access_indexes == true` (the `ssix` documents
    /// the preceding `sidx`); when `emit_random_access_indexes` is `false`,
    /// this flag has no effect. Each emitted `ssix` carries
    /// `subsegment_count == 1` (matching the one-reference `sidx`) with two
    /// ranges that together cover the whole subsegment (`styp? + prft? +
    /// moof + mdat`):
    ///
    /// 1. `level = ssix_levels.0` → the leading metadata bytes
    ///    (`styp? + prft? + moof`),
    /// 2. `level = ssix_levels.1` → the trailing media bytes (`mdat`).
    ///
    /// The two level numbers should match level numbers assigned by the
    /// [`levels`](Self::levels) `leva`; the §8.16.4 "ranges partition the
    /// subsegment / ≥ 2 ranges" constraint is satisfied by construction.
    /// Default `false` (no `ssix`); when enabled the default
    /// `ssix_levels` is `(1, 2)`.
    pub emit_ssix: bool,
    /// The two `ssix` level numbers `(metadata_level, media_level)` used
    /// when [`emit_ssix`](Self::emit_ssix) is set: the first labels the
    /// leading `styp? + prft? + moof` range, the second the trailing
    /// `mdat` range. Defaults to `(1, 2)`. Ignored when `emit_ssix` is
    /// `false`.
    pub ssix_levels: (u8, u8),
    /// Per-track `trep` (TrackExtensionPropertiesBox, ISO/IEC 14496-12
    /// §8.8.15) records emitted inside the init `mvex`.
    ///
    /// When non-empty, the muxer writes one `trep` per record after the
    /// `trex` boxes (and after any `leva`), in slice order. Each record
    /// is a [`demux::TrepRecord`](crate::demux::TrepRecord) carrying its
    /// `track_id` and child boxes; the one base-spec-defined child,
    /// `assp` (AlternativeStartupSequencePropertiesBox, §8.8.16), is
    /// serialised from its typed [`AsspRecord`](crate::demux::AsspRecord)
    /// when present on a [`TrepChild`](crate::demux::TrepChild). The
    /// records read back through the demuxer's `mvex` walk (`trep_<n>`
    /// metadata + `Mp4Demuxer::treps()`).
    ///
    /// §8.8.15.1 fixes quantity at zero or one `trep` per track; the
    /// muxer serialises whatever is supplied verbatim (the per-track
    /// uniqueness is the caller's responsibility). Empty by default —
    /// most fragmented files don't declare track extension properties.
    pub treps: Vec<crate::demux::TrepRecord>,
    /// Write a `mehd` (MovieExtendsHeaderBox, ISO/IEC 14496-12 §8.8.2)
    /// as the first child of the init-segment `mvex`, sealing the
    /// file's overall presentation duration at `write_trailer`.
    ///
    /// §8.8.2.3 defines `fragment_duration` as "the duration of the
    /// longest track, including movie fragments" in the movie
    /// timescale — a value only known once the last fragment is laid
    /// down. The muxer therefore reserves a version-1 (64-bit) `mehd`
    /// with `fragment_duration = 0` at `write_header` and patches the
    /// eight duration bytes in place at `write_trailer` (the output is
    /// `WriteSeek`, so the seek-back is always available). A sealed
    /// file then demuxes with an authoritative `duration_micros` even
    /// though its `mvhd.duration` is 0 (no moov-resident samples); the
    /// demuxer surfaces the raw value as the `mehd_fragment_duration`
    /// metadata key. If `write_trailer` is never reached (a truncated
    /// live capture), the placeholder 0 is exactly the "value unknown"
    /// posture readers already handle — §8.8.2.1 says the overall
    /// duration must then be computed by examining each fragment.
    ///
    /// Default `false`: no `mehd` is written and the init segment is
    /// byte-identical to before (the right choice for live/low-latency
    /// output where the init segment ships before the stream ends).
    pub write_mehd: bool,
}

impl FragmentedOptions {
    /// Set `cadence`.
    pub fn with_cadence(mut self, cadence: FragmentCadence) -> Self {
        self.cadence = cadence;
        self
    }

    /// Set `styp`.
    pub fn with_styp(mut self, styp: Option<BrandPreset>) -> Self {
        self.styp = styp;
        self
    }

    /// Set `emit_random_access_indexes`.
    pub fn with_emit_random_access_indexes(mut self, emit_random_access_indexes: bool) -> Self {
        self.emit_random_access_indexes = emit_random_access_indexes;
        self
    }

    /// Set `levels`.
    pub fn with_levels(mut self, levels: Vec<crate::demux::LevaEntry>) -> Self {
        self.levels = levels;
        self
    }

    /// Set `emit_ssix`.
    pub fn with_emit_ssix(mut self, emit_ssix: bool) -> Self {
        self.emit_ssix = emit_ssix;
        self
    }

    /// Set `ssix_levels`.
    pub fn with_ssix_levels(mut self, ssix_levels: (u8, u8)) -> Self {
        self.ssix_levels = ssix_levels;
        self
    }

    /// Set `treps`.
    pub fn with_treps(mut self, treps: Vec<crate::demux::TrepRecord>) -> Self {
        self.treps = treps;
        self
    }

    /// Set `write_mehd`.
    pub fn with_write_mehd(mut self, write_mehd: bool) -> Self {
        self.write_mehd = write_mehd;
        self
    }
}

impl Default for FragmentedOptions {
    fn default() -> Self {
        Self {
            cadence: FragmentCadence::EverySeconds(2.0),
            styp: Some(BrandPreset::Custom {
                major: *b"msdh",
                compatible: vec![*b"msdh", *b"msix"],
            }),
            emit_random_access_indexes: true,
            levels: Vec::new(),
            emit_ssix: false,
            ssix_levels: (1, 2),
            treps: Vec::new(),
            write_mehd: false,
        }
    }
}

/// Per-track sample-group emission request.
///
/// Each entry attaches an `sbgp` (SampleToGroupBox), `csgp`
/// (CompactSampleToGroupBox) and / or `sgpd` (SampleGroupDescriptionBox)
/// box into one track's `stbl`. The halves share `grouping_type`; the
/// writer simply serialises whatever the caller supplies — content
/// interpretation belongs to a layer that knows the grouping-type
/// semantics (per ISO/IEC 14496-12 §8.9).
///
/// Multiple `TrackSampleGroups` entries may target the same
/// `stream_index`; they accumulate in encounter order. The muxer
/// emits all `sgpd` boxes first, then all `sbgp` boxes, then all
/// `csgp` boxes, after the chunk-offset table inside each track's
/// `stbl`. `sbgp` and `csgp` are *alternative* encodings of the same
/// per-sample → group mapping (§8.9.5: "at most one `csgp` *or* `sbgp`
/// with a given `grouping_type` may exist per track"); a caller picks
/// one form per `grouping_type` and never both.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct TrackSampleGroups {
    /// Index into the muxer's `streams` slice (the stream slot that
    /// owns these groups).
    pub stream_index: usize,
    /// `sbgp` boxes to emit for this track. Order is preserved.
    pub sbgp: Vec<crate::sample_groups::SampleToGroup>,
    /// `sgpd` boxes to emit for this track. Order is preserved.
    pub sgpd: Vec<crate::sample_groups::SampleGroupDescription>,
    /// `csgp` (CompactSampleToGroupBox, §8.9.5) boxes to emit for this
    /// track — the compact, bit-packed alternative to `sbgp` for tracks
    /// whose per-sample group membership is periodic. Order is preserved
    /// and they follow any `sbgp`. Use `csgp` *or* `sbgp` for a given
    /// `grouping_type`, never both.
    pub csgp: Vec<crate::sample_groups::CompactSampleToGroup>,
}

impl TrackSampleGroups {
    /// Set `stream_index`.
    pub fn with_stream_index(mut self, stream_index: usize) -> Self {
        self.stream_index = stream_index;
        self
    }

    /// Set `sbgp`.
    pub fn with_sbgp(mut self, sbgp: Vec<crate::sample_groups::SampleToGroup>) -> Self {
        self.sbgp = sbgp;
        self
    }

    /// Set `sgpd`.
    pub fn with_sgpd(mut self, sgpd: Vec<crate::sample_groups::SampleGroupDescription>) -> Self {
        self.sgpd = sgpd;
        self
    }

    /// Set `csgp`.
    pub fn with_csgp(mut self, csgp: Vec<crate::sample_groups::CompactSampleToGroup>) -> Self {
        self.csgp = csgp;
        self
    }
}

/// An explicit per-track edit list for the muxer (ISO/IEC 14496-12
/// §8.6.5–6).
///
/// When a [`Mp4MuxerOptions::track_edit_lists`] entry targets a
/// stream, the muxer emits that track's `edts/elst` from the given
/// entries verbatim (serialised through `demux::build_elst_box`, so
/// the §8.6.6.3 round-trip rules apply — `media_rate_integer` must be
/// 0 or 1, the final entry may not be an empty edit, `media_time`
/// may not sit below the `-1` empty-edit sentinel, and the entry list
/// may not be empty; violations fail at `open` time). An explicit
/// list *overrides* the automatic start-delay emission for that track
/// and is written even when [`Mp4MuxerOptions::write_edit_list`] is
/// `false` (the flag governs only the automatic behaviour).
///
/// This is the write-side dual of `Mp4Demuxer::edit_list`: a remuxer
/// carries a source's elst across by feeding the demuxer's slice
/// straight back in. Note the §8.6.6.3 unit split — each entry's
/// `segment_duration` is in the *movie* timescale (this muxer writes
/// movie timescale 1000) while `media_time` is in the track's media
/// timescale.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct TrackEditList {
    /// Index into the muxer's `streams` slice (the stream slot that
    /// owns this edit list).
    pub stream_index: usize,
    /// The `elst` entries, emitted in order.
    pub entries: Vec<crate::demux::EditListEntry>,
}

impl TrackEditList {
    /// Set `stream_index`.
    pub fn with_stream_index(mut self, stream_index: usize) -> Self {
        self.stream_index = stream_index;
        self
    }

    /// Set `entries`.
    pub fn with_entries(mut self, entries: Vec<crate::demux::EditListEntry>) -> Self {
        self.entries = entries;
        self
    }
}

/// Gapless audio timing for one track, written by the muxer.
///
/// An audio encoder puts `priming` samples of delay ahead of the
/// signal and pads the last frame with `remainder` samples. This
/// directive records both so a reader can cut the decoded audio to
/// the original length, in up to two carriages:
///
/// * **Edit list + roll group** ([`Self::write_edit_list`], on by
///   default): one `elst` entry with `media_time = priming` and
///   `segment_duration` = the valid length (ISO/IEC 14496-12 §8.6.6),
///   plus a `roll` sample group whose `roll_distance` is
///   [`Self::roll_distance`] (§10.1) marking the edit as excluding
///   encoder delay. `segment_duration` is in the movie timescale,
///   which [`Mp4MuxerOptions::movie_timescale`] therefore defaults to
///   this track's sample rate; forcing another value (1000, say)
///   rounds the valid length down to that resolution.
/// * **`iTunSMPB` freeform item** ([`Self::write_itunsmpb`], on by
///   default): `moov/udta/meta/ilst/----` with the sample-exact
///   priming, padding and valid counts. One per file, so only the
///   first audio stream may carry it. Readers that take the item into
///   account may do so only for an `.m4a`-branded file:
///   [`BrandPreset::M4a`].
///
/// `priming`, `remainder` and `valid` are in the track's media
/// timescale, which this muxer sets to the stream's sample rate — i.e.
/// they are sample counts at the rate the sample entry declares. When
/// `valid` is `None` it is derived at finalisation as the track's
/// total duration minus `priming` and `remainder`. A fragmented
/// output writes its `moov` before any sample: with `valid` given
/// both carriages are complete in the init segment; without it the
/// edit is first written in the §8.6.6.1 open-ended form
/// (`segment_duration = 0`) with a zeroed item, and `write_trailer`
/// seeks back and fills both in — so a stream cut before the trailer,
/// or an init segment copied away early, still carries the priming.
///
/// Packets are written as they are: the first packet sits at media
/// time zero whatever its timestamp, and the edit list alone moves the
/// presentation start. The demux dual is `Mp4Demuxer::gapless_timing`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TrackGapless {
    /// Index into the muxer's `streams` slice. Must be an audio stream.
    pub stream_index: usize,
    /// Encoder delay: samples to drop before the first valid one.
    pub priming: u64,
    /// Padding after the last valid sample.
    pub remainder: u64,
    /// Valid sample count; `None` derives it from the track duration.
    pub valid: Option<u64>,
    /// Write the `elst` entry and the `roll` sample group.
    pub write_edit_list: bool,
    /// Write the `iTunSMPB` freeform metadata item.
    pub write_itunsmpb: bool,
    /// `roll_distance` of the `roll` group (§10.1.1.3): `-1` — one
    /// packet of decoder pre-roll — unless set otherwise. `0` is not a
    /// legal distance and omits the group.
    pub roll_distance: i16,
}

impl TrackGapless {
    /// Gapless timing for `stream_index` with both carriages enabled.
    pub fn new(stream_index: usize, priming: u64, remainder: u64) -> Self {
        Self {
            stream_index,
            priming,
            remainder,
            valid: None,
            write_edit_list: true,
            write_itunsmpb: true,
            roll_distance: -1,
        }
    }

    /// Set `valid`.
    pub fn with_valid(mut self, valid: Option<u64>) -> Self {
        self.valid = valid;
        self
    }

    /// Set `write_edit_list`.
    pub fn with_write_edit_list(mut self, write_edit_list: bool) -> Self {
        self.write_edit_list = write_edit_list;
        self
    }

    /// Set `write_itunsmpb`.
    pub fn with_write_itunsmpb(mut self, write_itunsmpb: bool) -> Self {
        self.write_itunsmpb = write_itunsmpb;
        self
    }

    /// Set `roll_distance`.
    pub fn with_roll_distance(mut self, roll_distance: i16) -> Self {
        self.roll_distance = roll_distance;
        self
    }
}

/// Per-track CENC protection signalling for the muxer (ISO/IEC
/// 14496-12 §8.12 envelope + ISO/IEC 23001-7 §4.1 carriage).
///
/// When a [`Mp4MuxerOptions::track_protection`] entry targets a
/// stream, the muxer wraps that track's sample entry into its
/// protected form: the FourCC becomes `encv` / `enca` / `enct` /
/// `encs` (per the stream's media type) and a `sinf` box —
/// `frma(original_format)` + `schm(scheme_type, scheme_version)` +
/// `schi(tenc)` — is appended to the entry body, exactly the shape
/// this crate's demuxer unwraps back to the original codec id plus
/// `protection_scheme` / `cenc_default_*` options.
///
/// The muxer signals protection only — packet payloads are written
/// as handed in. The caller encrypts each sample first (e.g. via
/// `cenc_cipher::encrypt_sample_in_place` with a
/// `CencSchemeDecision` built from this same `(scheme_type, tenc)`
/// pair) and carries the per-sample IVs / subsample maps through its
/// own `senc` / `saiz` / `saio` channel.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TrackProtection {
    /// Index into the muxer's `streams` slice (the stream to protect).
    pub stream_index: usize,
    /// §8.12.5 `scheme_type` FourCC — one of the ISO/IEC 23001-7 §10
    /// schemes (`cenc` / `cbc1` / `cens` / `cbcs`) or a private
    /// dialect FourCC (validated structurally only in that case).
    pub scheme_type: [u8; 4],
    /// §8.12.5 32-bit `scheme_version` word. Every ISO/IEC 23001-7
    /// edition to date uses `0x0001_0000` (the [`Default`] here).
    pub scheme_version: u32,
    /// Track-default encryption parameters written into `schi/tenc`
    /// (ISO/IEC 23001-7 §8.2). Must satisfy the same round-trip rules
    /// as `cenc::build_tenc_box` plus scheme coherence (a §10 scheme
    /// pins the `tenc` version; pattern schemes need a non-zero
    /// pattern pair) — violations fail at `open`.
    pub tenc: crate::cenc::TencBox,
}

impl TrackProtection {
    /// Build a record from its mandatory fields.
    pub fn new(
        stream_index: usize,
        scheme_type: [u8; 4],
        scheme_version: u32,
        tenc: crate::cenc::TencBox,
    ) -> Self {
        Self {
            stream_index,
            scheme_type,
            scheme_version,
            tenc,
        }
    }

    /// Set `stream_index`.
    pub fn with_stream_index(mut self, stream_index: usize) -> Self {
        self.stream_index = stream_index;
        self
    }

    /// Set `scheme_type`.
    pub fn with_scheme_type(mut self, scheme_type: [u8; 4]) -> Self {
        self.scheme_type = scheme_type;
        self
    }

    /// Set `scheme_version`.
    pub fn with_scheme_version(mut self, scheme_version: u32) -> Self {
        self.scheme_version = scheme_version;
        self
    }

    /// Set `tenc`.
    pub fn with_tenc(mut self, tenc: crate::cenc::TencBox) -> Self {
        self.tenc = tenc;
        self
    }
}

/// Seconds between the ISO/IEC 14496-12 epoch (1904-01-01 00:00:00 UTC,
/// the QuickTime/ISOBMFF header-timestamp origin) and the Unix epoch
/// (1970-01-01 00:00:00 UTC).
///
/// Header timestamps (`mvhd` / `tkhd` / `mdhd` `creation_time` and
/// `modification_time`) count seconds from the *1904* origin, so a Unix
/// timestamp has to be shifted by this constant before it goes into a
/// box. [`mp4_secs_from_unix_secs`] does that with the range checks.
///
/// Note the unit: these three header fields count *seconds*. The
/// ISO/IEC 23008-12 item properties `crtt` / `mdft` share the same 1904
/// origin but count **microseconds**, so this constant does not convert
/// them.
pub const MP4_EPOCH_OFFSET_SECS: u64 = 2_082_844_800;

/// Convert a Unix timestamp (seconds since 1970-01-01 UTC) into the
/// ISO/IEC 14496-12 header form (seconds since 1904-01-01 UTC) for
/// [`Mp4MuxerOptions::creation_time`].
///
/// Returns `None` for instants before 1904-01-01, which the unsigned
/// box field cannot represent. [`unix_secs_from_mp4_secs`] is the
/// inverse, for timestamps read back off a file.
pub fn mp4_secs_from_unix_secs(unix_secs: i64) -> Option<u64> {
    // i128 keeps the add exact for every i64 input; the result is then
    // range-checked back into the unsigned box field.
    let shifted = unix_secs as i128 + MP4_EPOCH_OFFSET_SECS as i128;
    u64::try_from(shifted).ok()
}

/// Convert an ISO/IEC 14496-12 header timestamp (seconds since
/// 1904-01-01 UTC, as carried by `mvhd` / `tkhd` / `mdhd` and surfaced
/// by the demuxer's header-timestamp accessors) back to a Unix
/// timestamp.
///
/// Never fails: values above `i64::MAX + MP4_EPOCH_OFFSET_SECS`
/// saturate at `i64::MAX` rather than wrapping. The inverse of
/// [`mp4_secs_from_unix_secs`].
pub fn unix_secs_from_mp4_secs(mp4_secs: u64) -> i64 {
    // Only the top needs clamping: shifting a u64 down by the offset
    // floors the result at -MP4_EPOCH_OFFSET_SECS, so the i64 lower
    // bound cannot be reached.
    let shifted = mp4_secs as i128 - MP4_EPOCH_OFFSET_SECS as i128;
    shifted.min(i64::MAX as i128) as i64
}

/// Convert a [`std::time::SystemTime`] into the ISO/IEC 14496-12 header
/// form (seconds since 1904-01-01 UTC) for
/// [`Mp4MuxerOptions::creation_time`].
///
/// Sub-second precision is floored — the whole-second field always
/// names the second the instant falls *inside*, on both sides of 1970.
/// Returns `None` for instants before 1904-01-01.
pub fn mp4_secs_from_system_time(t: std::time::SystemTime) -> Option<u64> {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => MP4_EPOCH_OFFSET_SECS.checked_add(d.as_secs()),
        // Before 1970: representable only if it is still at or after
        // 1904. `e.duration()` counts *backwards* from the Unix epoch,
        // so a sub-second remainder means the instant sits one second
        // earlier than `as_secs()` alone would say — subtract it to
        // floor rather than round toward the future.
        Err(e) => {
            let back = e.duration();
            let secs = back
                .as_secs()
                .saturating_add(u64::from(back.subsec_nanos() > 0));
            MP4_EPOCH_OFFSET_SECS.checked_sub(secs)
        }
    }
}

/// A per-track override for the header timestamps (ISO/IEC 14496-12
/// §8.3.2 `tkhd` / §8.4.2 `mdhd`).
///
/// When a [`Mp4MuxerOptions::track_header_timestamps`] entry targets a
/// stream, that track's `tkhd` and `mdhd` carry these timestamps
/// instead of the movie-wide [`Mp4MuxerOptions::creation_time`] /
/// [`Mp4MuxerOptions::modification_time`]. The movie header (`mvhd`)
/// is unaffected — it only ever carries the movie-wide values. Tracks
/// with no entry keep the movie-wide values.
///
/// All values are in the header epoch: seconds since 1904-01-01 UTC
/// (see [`mp4_secs_from_unix_secs`]).
///
/// An entry is read as written — there is no per-field inheritance from
/// the movie-wide values. [`Self::track`] *is* the `tkhd` pair, and
/// [`Self::media`] is the `mdhd` pair when it carries one. The only
/// defaulting is the common case of a track whose media shares its
/// track's instants: `media: None` reuses [`Self::track`] rather than
/// making callers write the same pair twice.
///
/// A track that wants the movie-wide values in one box and its own in
/// the other spells both out — e.g. `track: movie_pair` alongside a
/// `media` override, rather than leaving a field unset and relying on
/// where it inherits from.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct TrackHeaderTimestamps {
    /// Index into the muxer's `streams` slice (the stream these
    /// timestamps apply to). Out-of-range indices fail at `open`.
    pub stream_index: usize,
    /// The §8.3.2 `tkhd` pair for this track, verbatim. The all-zero
    /// [`HeaderTimestamps::default`](crate::demux::HeaderTimestamps)
    /// is a real "unstamped" value, not "inherit the movie's".
    pub track: crate::demux::HeaderTimestamps,
    /// The §8.4.2 `mdhd` pair, for a source whose *media* was created
    /// or last modified at a different instant from the track that
    /// carries it (§8.4.2 dates the media, §8.3.2 the track — a
    /// producer may legitimately stamp them apart). `None` — the
    /// common case — reuses [`Self::track`].
    pub media: Option<crate::demux::HeaderTimestamps>,
}

impl TrackHeaderTimestamps {
    /// An override for `stream_index` whose `tkhd` carries `track` and
    /// whose `mdhd` reuses it (`media: None`).
    pub fn new(stream_index: usize, track: crate::demux::HeaderTimestamps) -> Self {
        Self {
            stream_index,
            track,
            media: None,
        }
    }

    /// Date the `mdhd` apart from the `tkhd`.
    pub fn with_media(mut self, media: crate::demux::HeaderTimestamps) -> Self {
        self.media = Some(media);
        self
    }
}

/// The media timescale (`mdhd`, ISO/IEC 14496-12 §8.4.2) to write one
/// stream at, overriding the muxer's own choice: see
/// [`Mp4MuxerOptions::track_timescales`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TrackTimescale {
    /// Index into the `streams` slice handed to the muxer.
    pub stream_index: usize,
    /// Ticks a second; not zero.
    pub timescale: u32,
}

impl TrackTimescale {
    /// `timescale` ticks a second for stream `stream_index`.
    pub fn new(stream_index: usize, timescale: u32) -> Self {
        Self {
            stream_index,
            timescale,
        }
    }
}

/// How the non-fragmented muxer groups a track's samples into chunks
/// (ISO/IEC 14496-12 §8.7.4). Whatever the policy, a chunk also ends
/// when another track's sample is written after it, since a chunk is a
/// contiguous run of one track's samples.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChunkPolicy {
    /// About one second of compressed audio (50 samples), one sample of
    /// video or PCM, per chunk.
    #[default]
    SampleCount,
    /// A chunk ends after each packet whose `flags.unit_boundary` is set,
    /// so the caller decides the interleave and the chunk sizes.
    PacketBoundaries,
    /// A chunk is a whole run of one track's consecutive samples — it
    /// ends only when another track's sample follows, or after 1024
    /// samples. The chunk tables then describe the interleave the
    /// caller wrote and nothing finer, which is the smallest `stco` /
    /// `stsc` a given `mdat` layout allows.
    TrackRuns,
}

/// Runtime options controlling how the MP4 muxer shapes its output.
///
/// Call [`Mp4MuxerOptions::default`] for the historical behavior of the
/// plain `"mp4"` registry entry (major=`mp42`, no faststart, no fragmentation).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Mp4MuxerOptions {
    /// `ftyp` brand preset written at the beginning of the file.
    pub brand: BrandPreset,
    /// If `true`, rewrite the file at `write_trailer` time so `moov` precedes
    /// `mdat` ("faststart" / "web-optimized" layout). Requires a seekable
    /// output (which `WriteSeek` already provides). Mutually exclusive with
    /// `fragmented`.
    pub faststart: bool,
    /// If `Some(...)`, switch the muxer to fragmented-MP4 mode (DASH / HLS /
    /// Smooth-Streaming / CMAF). The first call to `write_header` emits
    /// `ftyp + moov` (with `mvex+trex` defaults, no media samples); each
    /// fragment cadence boundary emits `styp? + moof + mdat`. Mutually
    /// exclusive with `faststart`.
    pub fragmented: Option<FragmentedOptions>,
    /// If `true` (the default), the muxer emits a per-track `edts/elst`
    /// (EditBox/EditListBox, ISO/IEC 14496-12 §8.6.5–6) whenever a track's
    /// first packet has a positive presentation timestamp. The edit list
    /// carries a leading **empty edit** (`media_time = -1`) of that start
    /// delay followed by a normal `media_time = 0` segment for the track's
    /// duration, so a player offsets the track start instead of beginning
    /// at presentation time 0 (the §8.6.5 "An empty edit is used to offset
    /// the start time of a track" idiom).
    ///
    /// Tracks whose first PTS is zero (or absent) get no `edts` — the
    /// implicit one-to-one timeline mapping applies. Set this to `false`
    /// to suppress edit-list emission entirely.
    pub write_edit_list: bool,
    /// Per-track sample-group declarations (`sbgp` + `sgpd`, ISO/IEC
    /// 14496-12 §8.9.2 / §8.9.3). Empty by default — most muxed files
    /// don't need sample groups. When non-empty, each
    /// [`TrackSampleGroups`] entry's `sbgp` / `sgpd` boxes are emitted
    /// into the target track's `stbl` after the chunk-offset table.
    pub track_sample_groups: Vec<TrackSampleGroups>,
    /// Explicit per-track edit lists (`edts`/`elst`, ISO/IEC 14496-12
    /// §8.6.5–6). Empty by default — the automatic start-delay
    /// emission (see [`Self::write_edit_list`]) covers the common
    /// case. A [`TrackEditList`] entry overrides the automatic elst
    /// for its stream and is emitted even when `write_edit_list` is
    /// `false`. Validated at `open` through `demux::build_elst_box`'s
    /// §8.6.6.3 round-trip rules.
    pub track_edit_lists: Vec<TrackEditList>,
    /// Reserve a 64-bit `largesize` header for the `mdat` box so the
    /// media payload may exceed 4 GiB (ISO/IEC 14496-12 §4.2 extended
    /// size form: `size == 1` then an `unsigned int(64) largesize`).
    ///
    /// The plain 32-bit `mdat` header can only describe a box up to
    /// `u32::MAX` bytes; without this flag the muxer errors at
    /// `write_trailer` if the accumulated payload would overflow that.
    /// Because the direct-write path streams `mdat` to the output before
    /// the final size is known, the header form has to be chosen *up
    /// front* — so a producer that expects a >4 GiB `mdat` (long
    /// uncompressed captures, multi-hour high-bitrate masters) sets this
    /// to `true` to reserve the 16-byte largesize header. The 8 extra
    /// bytes are the only cost for files that stay under 4 GiB, so the
    /// default is `false` (compact 32-bit header, byte-identical to the
    /// historical output). `co64` chunk offsets are still chosen
    /// automatically when any chunk offset itself exceeds `u32::MAX`,
    /// independent of this flag.
    pub large_mdat: bool,
    /// Per-track CENC protection signalling (ISO/IEC 14496-12 §8.12 +
    /// ISO/IEC 23001-7). Empty by default. Each [`TrackProtection`]
    /// entry wraps the target stream's sample entry into its `enc*`
    /// protected form with a `sinf`(`frma`+`schm`+`schi`/`tenc`)
    /// envelope. See [`TrackProtection`] for the caller's encryption
    /// responsibilities.
    pub track_protection: Vec<TrackProtection>,
    /// Header creation timestamp written into `mvhd` (§8.2.2), `tkhd`
    /// (§8.3.2) and `mdhd` (§8.4.2), in **seconds since 1904-01-01
    /// UTC** — the ISOBMFF header epoch, not the Unix one. Build the
    /// value with [`mp4_secs_from_unix_secs`] /
    /// [`mp4_secs_from_system_time`] rather than by hand.
    ///
    /// `None` (the default) leaves the creation half zero — the
    /// historical behaviour and the §8.2.2 "unset" reading; the header
    /// is all-zero only when nothing else stamps it, since
    /// [`Self::modification_time`] and the per-track entries are
    /// written independently. `Some(t)` writes `t` into both
    /// `creation_time` and `modification_time` of all three headers,
    /// matching `ffmpeg -metadata creation_time=…`; set
    /// [`Self::modification_time`] to drive the two apart, and
    /// [`Self::track_header_timestamps`] to override `tkhd` / `mdhd`
    /// per track.
    ///
    /// A timestamp past 2040-02-06 exceeds `u32::MAX` and so cannot fit
    /// the version-0 layout; the affected box is promoted to version 1
    /// (64-bit time and duration fields) automatically, per box.
    pub creation_time: Option<u64>,
    /// Header modification timestamp for `mvhd` / `tkhd` / `mdhd`, in
    /// seconds since 1904-01-01 UTC.
    ///
    /// `None` (the default) reuses [`Self::creation_time`] — a freshly
    /// written file is created and last modified at one instant. Set
    /// it when the two differ, e.g. a remux preserving a source's
    /// history. Drives the version-1 promotion the same way
    /// `creation_time` does, and is written even when `creation_time`
    /// is `None`: the resulting `creation = 0, modification = t` is a
    /// shape real files carry and the demuxer reports.
    pub modification_time: Option<u64>,
    /// Per-track overrides for the `tkhd` / `mdhd` timestamps. Empty by
    /// default — [`Self::creation_time`] covers the common case of one
    /// instant for the whole movie. An entry replaces both halves of
    /// the pair for the track it names, rather than inheriting either
    /// from the movie-wide values. First matching entry per stream
    /// wins; see [`TrackHeaderTimestamps`].
    pub track_header_timestamps: Vec<TrackHeaderTimestamps>,
    /// `pssh` (ProtectionSystemSpecificHeaderBox, ISO/IEC 23001-7
    /// §8.1) boxes emitted at `moov` level, after the `trak` boxes —
    /// one per DRM system the content keys are provisioned for.
    /// Empty by default (no box). Serialised through
    /// `cenc::build_pssh_box`, so a record that would not round-trip
    /// (a v0 record carrying KIDs, oversize counts) fails at
    /// `write_trailer` (non-fragmented) / `write_header` (fragmented
    /// init segment) rather than emitting a malformed box.
    pub pssh: Vec<crate::cenc::PsshBox>,
    /// How samples are grouped into chunks (non-fragmented output).
    pub chunking: ChunkPolicy,
    /// Write each track's sample sizes as the compact `stz2` table
    /// (§8.7.3.3: 4, 8 or 16 bits a sample) instead of `stsz` (32 bits
    /// a sample) when every size fits 16 bits and they are not all
    /// equal. `false` by default: `stsz` is the form every reader
    /// knows. Non-fragmented output only (a fragmented `moov` holds no
    /// samples).
    pub compact_sample_sizes: bool,
    /// Gapless audio timing per track: encoder priming and end padding
    /// written as an edit list with a `roll` group and/or the
    /// `iTunSMPB` metadata item. Empty by default (nothing written).
    /// See [`TrackGapless`].
    pub track_gapless: Vec<TrackGapless>,
    /// The `mvhd` timescale (§8.2.2), which is also the unit of `tkhd`
    /// durations and of every `elst` `segment_duration`.
    ///
    /// `None` (the default) picks it: the media timescale — the sample
    /// rate — of the first track with a [`TrackGapless`] edit list, so
    /// that edit list is sample-exact, and `1000` otherwise (the
    /// historical value). `Some(n)` fixes it; zero is rejected at
    /// `open`.
    pub movie_timescale: Option<u32>,
    /// Media timescales (`mdhd`, §8.4.2) chosen by the caller, one
    /// [`TrackTimescale`] per stream to override. A stream without one
    /// gets the timescale its own clock asks for: the sample rate for
    /// audio, otherwise the denominator of its time base (`1/24` → 24,
    /// `1001/30000` → 30000), so every timestamp is a whole number of
    /// ticks; a stream with no usable time base gets a multiple of its
    /// frame rate, else 90000. Timestamps that are not whole ticks of a
    /// chosen timescale are rounded to the nearest tick one by one, so
    /// the error never exceeds half a tick and does not accumulate.
    ///
    /// A muxer opened through the container registry has no
    /// `Mp4MuxerOptions`: there the same choice is the stream option
    /// `mp4.timescale` (`StreamInfo::params.options`), which an entry
    /// here overrides.
    pub track_timescales: Vec<TrackTimescale>,
}

impl Mp4MuxerOptions {
    /// Set `brand`.
    pub fn with_brand(mut self, brand: BrandPreset) -> Self {
        self.brand = brand;
        self
    }

    /// Set `faststart`.
    pub fn with_faststart(mut self, faststart: bool) -> Self {
        self.faststart = faststart;
        self
    }

    /// Set `fragmented`.
    pub fn with_fragmented(mut self, fragmented: Option<FragmentedOptions>) -> Self {
        self.fragmented = fragmented;
        self
    }

    /// Set `write_edit_list`.
    pub fn with_write_edit_list(mut self, write_edit_list: bool) -> Self {
        self.write_edit_list = write_edit_list;
        self
    }

    /// Set `track_sample_groups`.
    pub fn with_track_sample_groups(mut self, track_sample_groups: Vec<TrackSampleGroups>) -> Self {
        self.track_sample_groups = track_sample_groups;
        self
    }

    /// Set `track_edit_lists`.
    pub fn with_track_edit_lists(mut self, track_edit_lists: Vec<TrackEditList>) -> Self {
        self.track_edit_lists = track_edit_lists;
        self
    }

    /// Set `large_mdat`.
    pub fn with_large_mdat(mut self, large_mdat: bool) -> Self {
        self.large_mdat = large_mdat;
        self
    }

    /// Set `track_protection`.
    pub fn with_track_protection(mut self, track_protection: Vec<TrackProtection>) -> Self {
        self.track_protection = track_protection;
        self
    }

    /// Set `creation_time`.
    pub fn with_creation_time(mut self, creation_time: Option<u64>) -> Self {
        self.creation_time = creation_time;
        self
    }

    /// Set `modification_time`.
    pub fn with_modification_time(mut self, modification_time: Option<u64>) -> Self {
        self.modification_time = modification_time;
        self
    }

    /// Set `track_header_timestamps`.
    pub fn with_track_header_timestamps(
        mut self,
        track_header_timestamps: Vec<TrackHeaderTimestamps>,
    ) -> Self {
        self.track_header_timestamps = track_header_timestamps;
        self
    }

    /// Set `pssh`.
    pub fn with_pssh(mut self, pssh: Vec<crate::cenc::PsshBox>) -> Self {
        self.pssh = pssh;
        self
    }

    /// Set `chunking`.
    pub fn with_chunking(mut self, chunking: ChunkPolicy) -> Self {
        self.chunking = chunking;
        self
    }

    /// Set `compact_sample_sizes`.
    pub fn with_compact_sample_sizes(mut self, compact_sample_sizes: bool) -> Self {
        self.compact_sample_sizes = compact_sample_sizes;
        self
    }

    /// Set `track_gapless`.
    pub fn with_track_gapless(mut self, track_gapless: Vec<TrackGapless>) -> Self {
        self.track_gapless = track_gapless;
        self
    }

    /// Set `movie_timescale`.
    /// Write stream `stream_index` at the media timescale `timescale`
    /// (see [`Mp4MuxerOptions::track_timescales`]); a second call for
    /// the same stream replaces the first.
    pub fn with_track_timescale(mut self, stream_index: usize, timescale: u32) -> Self {
        self.track_timescales
            .retain(|t| t.stream_index != stream_index);
        self.track_timescales
            .push(TrackTimescale::new(stream_index, timescale));
        self
    }

    /// Replace the whole [`Mp4MuxerOptions::track_timescales`] list.
    pub fn with_track_timescales(mut self, track_timescales: Vec<TrackTimescale>) -> Self {
        self.track_timescales = track_timescales;
        self
    }

    pub fn with_movie_timescale(mut self, movie_timescale: u32) -> Self {
        self.movie_timescale = Some(movie_timescale);
        self
    }
}

impl Default for Mp4MuxerOptions {
    fn default() -> Self {
        Self {
            brand: BrandPreset::Mp4,
            faststart: false,
            fragmented: None,
            write_edit_list: true,
            track_sample_groups: Vec::new(),
            track_edit_lists: Vec::new(),
            large_mdat: false,
            track_protection: Vec::new(),
            creation_time: None,
            modification_time: None,
            track_header_timestamps: Vec::new(),
            pssh: Vec::new(),
            chunking: ChunkPolicy::default(),
            compact_sample_sizes: false,
            track_gapless: Vec::new(),
            movie_timescale: None,
            track_timescales: Vec::new(),
        }
    }
}

impl Mp4MuxerOptions {
    /// The `mvhd` (§8.2.2) pair. Movie-wide values only — a per-track
    /// override never reaches the movie header. Unset collapses to 0,
    /// the "not stamped" encoding.
    pub(crate) fn resolve_movie_timestamps(&self) -> crate::demux::HeaderTimestamps {
        crate::demux::HeaderTimestamps {
            creation_time: self.creation_time.unwrap_or(0),
            // A modification time set without a creation time is
            // unusual but representable, and real files carry the
            // shape — so write it rather than second-guessing.
            modification_time: self.modification_time.or(self.creation_time).unwrap_or(0),
        }
    }

    /// The `tkhd` (§8.3.2) pair for one track: the entry's `track`
    /// pair verbatim when one targets this stream, else the movie-wide
    /// pair.
    pub(crate) fn resolve_track_timestamps(
        &self,
        stream_index: usize,
    ) -> crate::demux::HeaderTimestamps {
        match self.track_entry(stream_index) {
            Some(e) => e.track,
            None => self.resolve_movie_timestamps(),
        }
    }

    /// The `mdhd` (§8.4.2) pair for one track: the entry's `media`
    /// override if it carries one, else the same pair its `tkhd` got.
    pub(crate) fn resolve_media_timestamps(
        &self,
        stream_index: usize,
    ) -> crate::demux::HeaderTimestamps {
        match self.track_entry(stream_index) {
            Some(e) => e.media.unwrap_or(e.track),
            None => self.resolve_movie_timestamps(),
        }
    }

    /// First [`TrackHeaderTimestamps`] targeting `stream_index`, if any.
    fn track_entry(&self, stream_index: usize) -> Option<&TrackHeaderTimestamps> {
        self.track_header_timestamps
            .iter()
            .find(|c| c.stream_index == stream_index)
    }

    /// The movie timescale to write: the caller's, else the media
    /// timescale of the first track with a gapless edit list
    /// (`media_time_scale` maps a stream index to it), else
    /// `automatic` — the timescale on which the automatic edit lists
    /// are exact — else 1000.
    pub(crate) fn resolve_movie_timescale(
        &self,
        media_time_scale: impl Fn(usize) -> u32,
        automatic: Option<u32>,
    ) -> u32 {
        self.movie_timescale
            .or_else(|| {
                self.track_gapless
                    .iter()
                    .find(|g| g.write_edit_list)
                    .map(|g| media_time_scale(g.stream_index))
                    .filter(|&scale| scale != 0)
            })
            .or(automatic.filter(|&scale| scale != 0))
            .unwrap_or(1000)
    }

    /// The media timescale the caller chose for `stream_index`.
    pub(crate) fn timescale_for(&self, stream_index: usize) -> Option<u32> {
        self.track_timescales
            .iter()
            .find(|t| t.stream_index == stream_index)
            .map(|t| t.timescale)
    }

    /// Reject, at `open`, a [`TrackTimescale`] of zero or for a stream
    /// that does not exist.
    pub(crate) fn validate_track_timescales(
        &self,
        stream_count: usize,
    ) -> oxideav_core::Result<()> {
        for t in &self.track_timescales {
            if t.stream_index >= stream_count {
                return Err(oxideav_core::Error::invalid(format!(
                    "mp4 muxer: track_timescales stream_index {} out of range ({} streams)",
                    t.stream_index, stream_count
                )));
            }
            if t.timescale == 0 {
                return Err(oxideav_core::Error::invalid(format!(
                    "mp4 muxer: track_timescales entry for stream {} is zero",
                    t.stream_index
                )));
            }
        }
        Ok(())
    }

    /// The [`TrackGapless`] directive targeting `stream_index`, if any.
    pub(crate) fn gapless_for(&self, stream_index: usize) -> Option<&TrackGapless> {
        self.track_gapless
            .iter()
            .find(|g| g.stream_index == stream_index)
    }

    /// Reject, at `open`, a zero movie timescale and [`TrackGapless`]
    /// directives that could not be written faithfully: a stream slot
    /// that does not exist or is not audio, two directives for one
    /// stream, an edit list requested next to an explicit
    /// [`TrackEditList`] for the same stream, and an `iTunSMPB` item
    /// (one per file, read back against the first audio track) on any
    /// other stream or with counts past its 32-bit fields.
    pub(crate) fn validate_track_gapless(
        &self,
        streams: &[oxideav_core::StreamInfo],
    ) -> oxideav_core::Result<()> {
        use oxideav_core::{Error, MediaType};
        if self.movie_timescale == Some(0) {
            return Err(Error::invalid(
                "mp4 muxer: movie_timescale must be non-zero",
            ));
        }
        let first_audio = streams
            .iter()
            .position(|s| s.params.media_type == MediaType::Audio);
        for (n, g) in self.track_gapless.iter().enumerate() {
            let i = g.stream_index;
            let Some(s) = streams.get(i) else {
                return Err(Error::invalid(format!(
                    "mp4 muxer: track_gapless stream_index {i} out of range ({} streams)",
                    streams.len()
                )));
            };
            if s.params.media_type != MediaType::Audio {
                return Err(Error::invalid(format!(
                    "mp4 muxer: track_gapless stream {i} is not an audio stream"
                )));
            }
            if self.track_gapless[..n].iter().any(|o| o.stream_index == i) {
                return Err(Error::invalid(format!(
                    "mp4 muxer: two track_gapless directives for stream {i}"
                )));
            }
            if g.write_edit_list && self.track_edit_lists.iter().any(|e| e.stream_index == i) {
                return Err(Error::invalid(format!(
                    "mp4 muxer: stream {i} has both an explicit track_edit_lists entry \
                     and a track_gapless edit list"
                )));
            }
            if g.write_itunsmpb {
                if Some(i) != first_audio {
                    return Err(Error::invalid(format!(
                        "mp4 muxer: the iTunSMPB item describes the first audio stream; \
                         stream {i} is not it (clear write_itunsmpb)"
                    )));
                }
                if g.priming > u64::from(u32::MAX) || g.remainder > u64::from(u32::MAX) {
                    return Err(Error::invalid(
                        "mp4 muxer: iTunSMPB priming / remainder exceed 32 bits",
                    ));
                }
            }
        }
        Ok(())
    }

    /// Reject [`TrackHeaderTimestamps`] entries that name a stream slot
    /// that does not exist, at `open` rather than silently dropping
    /// the override at `write_trailer`.
    pub(crate) fn validate_track_header_timestamps(
        &self,
        stream_count: usize,
    ) -> oxideav_core::Result<()> {
        for c in &self.track_header_timestamps {
            if c.stream_index >= stream_count {
                return Err(oxideav_core::Error::invalid(format!(
                    "mp4 muxer: track_header_timestamps stream_index {} out of range ({} streams)",
                    c.stream_index, stream_count
                )));
            }
        }
        Ok(())
    }
}
