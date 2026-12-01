# oxideav-mp4

[![CI](https://github.com/OxideAV/oxideav-mp4/actions/workflows/ci.yml/badge.svg)](https://github.com/OxideAV/oxideav-mp4/actions/workflows/ci.yml) [![crates.io](https://img.shields.io/crates/v/oxideav-mp4.svg)](https://crates.io/crates/oxideav-mp4) [![docs.rs](https://docs.rs/oxideav-mp4/badge.svg)](https://docs.rs/oxideav-mp4) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Pure-Rust **MP4 / ISO Base Media File Format** container — demuxer
(probe + sample-table expansion + seek) and muxer (moov-at-end by
default, optional faststart rewrite). Three brand presets share one
implementation: `mp4`, `mov` (QuickTime), and `ismv` (Smooth Streaming
ftyp, non-fragmented layout). Zero C dependencies.

Part of the [oxideav](https://github.com/OxideAV/oxideav-workspace)
framework but usable standalone.

## Installation

```toml
[dependencies]
oxideav-core = "0.1"
oxideav-mp4 = "0.0"
```

## Quick use

### Demux an MP4 and feed packets into a codec

```rust
use oxideav_core::{ReadSeek, RuntimeContext};

let mut ctx = RuntimeContext::new();
oxideav_mp4::register(&mut ctx);
// ... register whichever codecs you care about (aac, flac, h264, mjpeg, ...),
// or everything at once with `oxideav_meta::register_all(&mut ctx)`.

let input: Box<dyn ReadSeek> = Box::new(std::fs::File::open("clip.mp4")?);
let mut dmx = ctx.containers.open_demuxer("mp4", input, &ctx.codecs)?;

// Sample entries are resolved to concrete codec ids. For `mp4a`/`mp4v`
// tracks the esds `objectTypeIndication` is honoured, so MP3-in-mp4
// comes out as "mp3", MPEG-1 video as "mpeg1video", AAC as "aac", etc.
let params = dmx.streams()[0].params.clone();
let mut dec = ctx.codecs.first_decoder(&params)?;
// (or `oxideav_pipeline::make_decoder(&ctx.codecs, &params)` for
// priority / preference-aware selection among several implementations)

loop {
    match dmx.next_packet() {
        Ok(pkt) => {
            dec.send_packet(&pkt)?;
            while let Ok(frame) = dec.receive_frame() {
                // ... use frame ...
                let _ = frame;
            }
        }
        Err(oxideav_core::Error::Eof) => break,
        Err(e) => return Err(e.into()),
    }
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Mux packets into an MP4

```rust
use oxideav_core::WriteSeek;
# let streams: Vec<oxideav_core::StreamInfo> = Vec::new();
# let packets: Vec<oxideav_core::Packet> = Vec::new();

let f = std::fs::File::create("out.mp4")?;
let ws: Box<dyn WriteSeek> = Box::new(f);
let mut mux = oxideav_mp4::muxer::open(ws, &streams)?;
mux.write_header()?;
for pkt in packets { mux.write_packet(&pkt)?; }
mux.write_trailer()?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Faststart (moov-at-front) layout

```rust
use oxideav_mp4::{BrandPreset, Mp4MuxerOptions};
# let ws: Box<dyn oxideav_core::WriteSeek> = Box::new(std::fs::File::create("out.mp4")?);
# let streams: Vec<oxideav_core::StreamInfo> = Vec::new();

let opts = Mp4MuxerOptions {
    brand: BrandPreset::Mp4,
    faststart: true,
    ..Mp4MuxerOptions::default()
};
let mut mux = oxideav_mp4::muxer::open_with_options(ws, &streams, opts)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

In faststart mode the muxer buffers mdat in memory and writes
`[ftyp][moov][mdat]` at `write_trailer` time, patching chunk offsets so
the file is streamable from the first byte.

## Scope

### Demuxer

Sample-entry FourCCs resolve to these codec ids:

| FourCC                   | Codec id                                |
|--------------------------|-----------------------------------------|
| `mp4a`                   | `aac` (no esds, OTI 0x40 / 0x66–0x68); esds OTI refines to `mp3` (0x69/0x6B), `ac3` (0xA5), `eac3` (0xA6), `dts` (0xA9); any other OTI is `mp4a:0x<oti>` |
| `mp4v`                   | `mpeg4video` (no esds, OTI 0x20); esds OTI refines to `mpeg1video`, `mpeg2video`, `h264`, `h265`, `mjpeg`, `jpeg2000`; any other OTI is `mp4v:0x<oti>` |
| `alac`                   | `alac`                                  |
| `fLaC` / `flac`          | `flac`                                  |
| `Opus` / `opus`          | `opus`                                  |
| `ac-3` / `AC-3`          | `ac3` (Dolby Digital, ETSI TS 102 366 Annex F) |
| `ec-3` / `EC-3`          | `eac3` (Dolby Digital Plus, ETSI TS 102 366 Annex G) |
| `dtsc` / `dtsh` / `dtsl` / `dtse` | `dts` (DTS Coherent Acoustics / DTS-HD HR / DTS-HD MA / DTS Express, ETSI TS 102 114) |
| `ulaw` / `alaw`          | `pcm_mulaw` / `pcm_alaw` (G.711)        |
| `avc1` / `avc3`          | `h264`                                  |
| `hvc1` / `hev1`          | `h265`                                  |
| `vp08`                   | `vp8`                                   |
| `vp09`                   | `vp9`                                   |
| `av01`                   | `av1`                                   |
| `jpeg` / `mjpa` / `mjpb` | `mjpeg`                                 |
| `s263` / `h263`          | `h263`                                  |
| `cvid` / `rle ` / `png ` / `gif ` / `tiff` / `SVQ1` / `SVQ3` / `dvc ` / `dvcp` | `cinepak` / `qtrle` / `png` / `gif` / `tiff` / `svq1` / `svq3` / `dvvideo` (QuickTime compression types) |
| `ima4` / `.mp3` / `ms\0\x55` / `ms\0\x02` / `ms\0\x11` | `adpcm_ima_qt` / `mp3` / `mp3` / `adpcm_ms` / `adpcm_ima_wav` (QuickTime sound formats) |
| `lpcm` / `sowt` / `twos` | `pcm_s16le` (endianness of `twos` is not re-swapped) |
| `tx3g`                   | `mov_text` (3GPP TS 26.245 timed text — "movtext") |
| `text`                   | `text` (QuickTime plain text)            |
| `wvtt`                   | `webvtt` (W3C WebVTT-in-ISOBMFF)         |
| `stpp`                   | `ttml` (XML / TTML subtitle)             |
| `sbtt` / `stxt`          | `sbtt` / `stxt` (BMFF §12.5–6 text)      |
| `c608` / `c708`          | `eia_608` / `eia_708` (closed captions)  |
| `encv` / `enca` / `enct` / `encs` | original FourCC recovered from `sinf/frma`; `params.options["protection_scheme"]` carries the `schm.scheme_type` (e.g. `cenc`, `cbcs`) |
| any other                | `mp4:<fourcc>` — callers can register their own decoder |

- Codec-specific config records (`avcC`, `hvcC`, `av1C`, `vpcC`,
  `dfLa`, `dac3`, `dec3`, esds DSI) are forwarded as `extradata`; an
  Opus `dOps` box is rebuilt into the RFC 7845 §5.1 identification
  header (`OpusHead`, version 1, little-endian fields).
- Audio stream parameters follow the codec configuration where the
  sample entry cannot be trusted: AAC rate and channel count from the
  AudioSpecificConfig, FLAC rate / channels / depth from STREAMINFO,
  ALAC from the magic cookie (the entry's 16.16 `samplerate` cannot
  hold 64 kHz and above).
- Uncompressed audio (`ipcm` / `fpcm`, `sowt` / `twos` / `in24` /
  `in32` / `fl32` / `fl64` / `raw ` / `lpcm`, and `ulaw` / `alaw`)
  counts one table sample per audio frame. Frames lasting one media
  tick are delivered up to 1024 to a packet — fewer at the end of a
  chunk, where the frame duration changes, and at an edit boundary —
  and `Mp4Demuxer::samples` lists those packets. Big-endian samples
  are delivered little-endian.
- Cover art: every image (well-known `data` type JPEG / PNG / BMP,
  QuickTime File Format Table 3-5) of the movie's metadata item list
  is an entry of `Demuxer::attached_pictures()`, the first one as the
  front cover. Metadata values are decoded by their type indicator
  (UTF-8, UTF-16, big-endian integers); a binary value is not surfaced
  as text.
- Chapters: `Demuxer::chapters()` lists the samples of the text track
  that a `chap` track reference names (QuickTime File Format, "Chapter
  Lists") — title from the text sample, start and end from its
  timestamps. The text track stays a stream.
- `StreamInfo::start_time` is the timestamp of the first presented
  packet (not before the start of the first edit);
  `StreamInfo::duration` is the media header's duration, or, for a
  track with fragments or an unknown (all-ones) duration, the end of
  its last sample.
- Video stream parameters state what the decoder will emit:
  `pixel_format` from `avcC` (SPS, or the record's high-profile fields
  when it holds no SPS), `hvcC` and `av1C`, and for VP9 from the first
  frame's uncompressed header; `width` / `height` reduced by the
  H.264 / HEVC SPS cropping window; `frame_rate` when every sample
  (the last aside) has the same duration.
- Sample-table expansion: `stts`, `stsc`, `stsz`/`stz2`, `stco`/`co64`,
  `stss`. `next_packet` serves samples in file-offset order.
- Fragmented MP4 (DASH / HLS / Smooth Streaming / CMAF): `mvex/trex`
  per-track defaults plus zero or more trailing `moof`+`mdat` pairs
  (`mfhd`, `traf`, `tfhd`, `tfdt`, `trun`) are stitched onto the
  initial sample table. `default-base-is-moof`, per-sample
  size/duration/flags/composition-time-offset overrides,
  `tfhd.base_data_offset`, and the per-traf
  `tfhd`/`trex` `sample_description_index` are all honoured. `styp`
  markers are skipped; `sidx` and `mfra`/`tfra` are parsed and drive
  the seek fast-paths (see "Seek strategy" below).
- Movie extends header (ISO/IEC 14496-12 §8.8.2, `mehd`): a sealed
  fragmented file's `mvex/mehd` MovieExtendsHeaderBox carries the
  overall presentation `fragment_duration` (in the movie timescale,
  per §8.8.2.3) — including all `moof` fragments — that an authoring
  step can write once the fragments are laid down. Both versions are
  read (v0 32-bit, v1 64-bit widened to `u64`). When present and
  non-zero, the value drives `Demuxer::duration_micros` and takes
  precedence over `mvhd.duration` — sealed fragmented files commonly
  carry `mvhd.duration = 0` (the moov has no resident samples that
  contribute to a non-fragment duration) and `mehd` is then the only
  authoritative total. The raw value (in the movie timescale) is also
  surfaced verbatim via `Demuxer::metadata()` as the
  `mehd_fragment_duration` key, for tooling wanting the untranslated
  number (e.g. CMAF live-edge probes confirming a producer's sealed
  total against their own running tally). Absent `mehd`, the key is
  not emitted and `duration_micros` falls back to `mvhd.duration` as
  before.
- Random-access trailer size check (ISO/IEC 14496-12 §8.8.12,
  `mfro`): the `mfra`'s MovieFragmentRandomAccessOffsetBox declares
  the size of the enclosing `mfra` so a player can locate the trailer
  from the last 16 bytes of the file. The declared value is surfaced
  on `Demuxer::metadata()` as `mfro_size`, and when it disagrees with
  the `mfra` box actually measured on disk a `mfro_size_mismatch` key
  (`declared=<d> actual=<a>`) flags the broken shortcut — the open and
  the `tfra` seek table are unaffected either way. Absent `mfro`, no
  keys are emitted.
- Empty-time track fragments (ISO/IEC 14496-12 §8.8.7, `tfhd`
  `duration-is-empty` flag 0x010000): a `traf` may insert "empty time"
  into a track instead of samples (§8.8.6.1 — e.g. audio silence
  suppression). The empty interval's length is the effective default
  sample duration (the `tfhd` override, else the `trex` default); the
  demuxer advances the track's running decode time by it, so a
  subsequent `tfdt`-less fragment lands after the gap (a `tfdt` inside
  the empty traf re-anchors the gap's start first). Per §8.8.8.1 "If
  the duration-is-empty flag is set in the tf_flags, there are no
  track runs" — a trun a non-conforming producer left inside an
  empty-duration traf is ignored rather than fabricating samples or
  double-counting the interval. Each gap is surfaced through
  `Demuxer::metadata()` as `frag_empty_duration_<n>` (`"track=<t>
  seq=<s> duration=<d>"`, moof-walk order, duration in the track's
  media timescale) and typed via
  `Mp4Demuxer::empty_duration_records()` (a slice of
  `demux::EmptyDurationRecord`), so a remuxer or validator can
  reconstruct where the gaps were. Absent empty-time inserts, no keys
  are emitted.
- Edit lists (ISO/IEC 14496-12 §8.6.5–6, `edts`/`elst`): the full
  explicit timeline map is applied to packet timestamps. Each edit
  segment contributes a constant presentation delta — a leading empty
  edit (`media_time = -1`) pushes the track's start out by its
  (movie-timescale) duration, an initial trim (`media_time > 0`)
  subtracts the trim point, a dwell (`media_rate_integer = 0`) inserts
  presentation time without consuming media, and multi-segment lists
  hop each mapped media range onto its presentation position
  (edit boundaries are summed in the movie timescale and each is
  converted to the nearest media tick, with saturating 128-bit math;
  a zero duration is the §8.6.6.1 open-ended
  "from `media_time` onwards" form). Media the list never presents —
  decode pre-roll before the first mapped composition time (e.g.
  priming samples ahead of a trim) and ranges excised between
  segments — is still delivered for decoding but carries the packet
  `discard` flag. Both v0 (32-bit) and v1 (64-bit) entry layouts are
  read. The mapping applies when the list is *media-monotonic*
  (non-decreasing `media_time` and per-segment delta across
  segments — every common shape: delay, trim, delay + trim, dwell
  inserts, padded excisions); a list that re-orders or repeats media
  falls back to the single leading-shift mapping so DTS stays
  monotonic. The same mapping covers moov-resident sample tables and
  `moof` fragments (the elst lives in the moov and spans the
  fragments). A muxer-written start-delay elst round-trips: demuxing
  our own output recovers the original packet pts including the
  delay. The declared list is also surfaced verbatim: typed via
  `Mp4Demuxer::edit_list(stream)` (a slice of `demux::EditListEntry` —
  `segment_duration` / `media_time` / `media_rate_integer` /
  `media_rate_fraction`, with `is_empty_edit()` / `is_dwell()`
  helpers) and flat via `params.options` as `elst_entry_count` +
  `elst_<n>` (`dur=<d> media_time=<mt> rate=<int>`). The standalone
  byte pair `demux::parse_elst_box` / `build_elst_box` round-trips
  the box byte-exact (auto v0/v1 width selection; build rejects
  §8.6.6.3 violations — a rate outside {0, 1}, a final empty edit, a
  `media_time` below the -1 sentinel, an empty entry list), so a
  remuxer can carry a source's elst across unchanged.
- Seek: `seek_to(stream, pts)` lands on the nearest sync-sample ≤ pts
  (or the first keyframe of the stream if none qualify).
- Metadata: 3GPP `udta` boxes (`titl`/`auth`/…) and iTunes-style
  `meta`/`ilst` are surfaced via `Demuxer::metadata()`.
- HEIF / MIAF item catalogue (ISO/IEC 14496-12 §8.11): a *file-level*
  `meta` box's item infrastructure is decoded into the public
  `demux::MetaItems` record — `pitm` (PrimaryItemBox §8.11.4), `iloc`
  (ItemLocationBox §8.11.3, the full v0/v1/v2 field-width-selector +
  construction-method + per-extent layout), `iinf`/`infe` (ItemInfoBox
  §8.11.6, every `infe` version 0–3, including the v2/3 32-bit
  `item_type` FourCC) and `iref` (ItemReferenceBox §8.11.12, typed
  from→to item-ID groups), plus the `meta`'s `hdlr` handler type. The
  structured records are reachable via `Mp4Demuxer::meta_items()`; a
  flat summary appears on `Demuxer::metadata()` as `meta_handler` /
  `meta_primary_item` / `meta_item_count` / `meta_item_<n>` /
  `meta_iloc_count` / `meta_iloc_<n>` (`id=<item_id>
  method=<construction_method> extents=<n> length=<total>` — where each
  item lives without downcasting) / `meta_iref_count` / `meta_iref_<n>`
  (`type=<fourcc> from=<item_id> to=<id,…>` — the relationship graph:
  thumbnail `thmb`, auxiliary `auxl`, derivation `dimg`, description
  `cdsc`, pre-derived `base`, predictive `pred`, tile-base `tbas`,
  scalable-base `exbl`, …). A plain iTunes `meta` (just
  `hdlr` + `ilst`) carries no §8.11 items and emits no `meta_*` keys.
  The standalone parsers `demux::parse_iloc_box` / `parse_pitm_box` /
  `parse_iinf_box` / `parse_iref_box` / `parse_meta_items` are public.
  This crate surfaces the item *catalogue* (locate / type / relate the
  items); it does not decode an item's codec payload. The `idat`
  (ItemDataBox §8.11.11) bytes are captured into `MetaItems::idat`;
  `MetaItems::item_byte_ranges(id)` resolves an item's extents to
  `(offset, length)` pairs (base-offset folded in, relative to the
  item's `construction_method` data origin) and
  `MetaItems::item_data_from_idat(id)` materialises an idat-resident
  item's concatenated bytes (with bounds checks). `meta_idat_len` is
  surfaced on `Demuxer::metadata()` when an `idat` is present. Write
  counterparts `demux::build_iloc_box` / `build_pitm_box` /
  `build_iinf_box` / `build_iref_box` / `build_idat_box` serialise each
  box byte-exact (the inverse of the parsers), so a caller can assemble
  a HEIF-style `meta` from `MetaItems` records; `build_iloc_box`
  rejects records that would not round-trip (bad field width, a v0 item
  with a non-zero construction method, etc.).
- HEIF / MIAF item properties (ISO/IEC 23008-12 §9.3 / §6.5, `iprp` /
  `ipco` / `ipma`): a file-level `meta`'s `iprp` ItemPropertiesBox is
  decoded into the public `demux::ItemProperties` (reachable via
  `MetaItems::iprp`) — the `ipco` ItemPropertyContainerBox property list
  (an implicitly 1-indexed sequence of property boxes) plus every `ipma`
  ItemPropertyAssociation box merged into per-item `(essential,
  property_index)` lists. `ItemProperties::properties_for(item_id)`
  resolves an item to its ordered `(essential, &ItemProperty)` pairs
  (transformative properties apply in sequence, §6.5.1; index-0 /
  out-of-range references are skipped) and `ItemProperties::property(idx)`
  looks up the 1-based `ipco` slot. The typed `demux::ItemProperty` enum
  models the base property set: `ispe` ImageSpatialExtents (§6.5.3),
  `pixi` PixelInformation (§6.5.6), `rloc` RelativeLocation (§6.5.7),
  `auxC` AuxiliaryType (§6.5.8, NUL-terminated URN + subtype tail), `irot`
  ImageRotation (§6.5.10), `imir` ImageMirroring (§6.5.12), `lsel`
  LayerSelector (§6.5.11), `udes` UserDescription (§6.5.20,
  lang/name/description/tags), `altt` AccessibilityText (§6.5.21), `iscl`
  ImageScaling (§6.5.13, a transformative H/V scale-ratio property), `rref`
  RequiredReferenceTypes (§6.5.17), `crtt` / `mdft` Creation / Modification
  time (§6.5.18–19, µs since 1904-01-01 UTC), plus `pasp` / `clap` / `colr`
  reusing this crate's existing 14496-12 records (§6.5.4 / §6.5.9 /
  §6.5.5); any unrecognised property box is preserved verbatim as
  `ItemProperty::Other` so its 1-based index slot survives a round-trip
  (the index an `ipma` references must stay stable). Reserved high bits on
  `irot` / `imir` are masked on read, and a property truncated for its
  declared type falls back to `Other` rather than reading past the end.
  The demuxer surfaces a compact summary on `Demuxer::metadata()`:
  `meta_iprp_property_count`, `meta_iprp_property_<n>` (a `<fourcc>
  <decoded>` token), and `meta_iprp_item_<n>` (`id=<id>
  props=<idx[,idx*…]>`, `*` marking an essential association). Public
  byte-exact builders `demux::build_iprp_box` / `build_ipco_box` /
  `build_ipma_box` / `build_item_property` are the inverses of the parsers
  (`parse_iprp_box` / `parse_ipco_box` / `parse_ipma_box`);
  `build_ipma_box` auto-selects the narrowest item-ID width (v0 16-bit / v1
  32-bit) and `property_index` width (`flags & 1` 7- / 15-bit), sorts
  entries by ascending `item_ID` (§9.3.1), and rejects an index past the
  15-bit ceiling. Absent `iprp`, no keys are emitted. This crate surfaces
  the property *catalogue*; applying a transform (rotate / mirror / scale /
  crop) to a decoded item is a renderer concern.
- HEIF / MIAF entity groups (ISO/IEC 23008-12 §9.4, `grpl` /
  `EntityToGroupBox`): a file-level `meta`'s `grpl` GroupsListBox is
  decoded into the public `demux::EntityGroups` (reachable via
  `MetaItems::grpl`) — every `EntityToGroupBox` (a FullBox whose FourCC is
  the `grouping_type`: `altr` alternatives where only one entity should be
  played, `ster` a two-entity stereo pair with entity 0 = left view, …)
  becomes a typed `demux::EntityToGroup` carrying the `grouping_type`,
  `group_id`, and the `entity_id` list (item IDs, or track IDs at file
  level). `EntityGroups::by_type(grouping_type)` filters (e.g. all `altr`
  alternative sets) and `EntityGroups::by_id(group_id)` locates a group.
  Surfaced on `Demuxer::metadata()` as `meta_grpl_group_count` plus
  `meta_grpl_group_<n>` (`type=<fourcc> id=<id> entities=<id,…>`). Public
  byte-exact builders `demux::build_grpl_box` / `build_entity_to_group_box`
  are the inverses of `parse_grpl_box`. An `EntityToGroupBox` whose
  `num_entities_in_group` overruns its body is dropped without aborting the
  `grpl` walk. Absent `grpl`, no keys are emitted.
- Extended language tag (ISO/IEC 14496-12 §8.4.6, `elng`): a track's
  `mdia/elng` ExtendedLanguageBox carries a NULL-terminated BCP 47
  (RFC 4646) tag richer than `mdhd`'s packed 3-char ISO 639-2 code
  (region / script / variant subtags). When present it is surfaced on
  `params.options["language"]` (e.g. `en-US`, `zh-Hant-HK`,
  `es-419`) and, per §8.4.6.1, overrides the `mdhd` language. Absent
  `elng`, the option is omitted (callers fall back to `mdhd`).
- Handler-type recognition (ISO/IEC 14496-12 §8.4.3): `soun` →
  Audio, `vide` → Video, `subt` / `sbtl` / `text` → Subtitle,
  `meta` → Data. Subtitle sample entries (`tx3g`, `text`, `wvtt`,
  `stpp`, `sbtt`, `stxt`, `c608`, `c708`) come out with
  `MediaType::Subtitle` and the per-codec id from the table above;
  their post-preamble payload (BMFF strings / tx3g header / vttC)
  is preserved verbatim in `params.extradata` for downstream
  renderers.
- Protected sample-entry unwrap (ISO/IEC 14496-12 §8.12): when the
  outer FourCC is `encv` / `enca` / `enct` / `encs`, the demuxer
  walks the inner `sinf` to recover the original codec FourCC
  from `frma` and the protection scheme from `schm`. The stream
  surfaces the un-transformed codec id so downstream decoders can
  be set up normally; `params.options["protection_scheme"]`
  carries the four-char scheme type (e.g. `cenc`, `cbcs`) so
  callers know packet payloads are still ciphertext.
- CENC metadata parsing (ISO/IEC 23001-7:2016): the three boxes
  that carry encryption framing on top of the §8.12 envelope are
  parsed structurally and surfaced to callers; the AES-128
  CTR / CBC decryption step itself lives in the `cenc_cipher`
  module (key acquisition stays with the caller).
  - `tenc` (§8.2 TrackEncryptionBox) — discovered inside
    `sinf/schi`. v0 captures `default_isProtected`,
    `default_Per_Sample_IV_Size`, and `default_KID`; v1 adds the
    `default_crypt_byte_block` / `default_skip_byte_block` pattern
    pair (for `cens` / `cbcs` schemes) and the
    `default_constant_IV` used when `isProtected==1 && IV_size==0`.
    Surfaced on `params.options` as `cenc_default_kid` (lowercase
    hex), `cenc_default_is_protected`, `cenc_default_iv_size`,
    `cenc_tenc_version`, and (v1 only) `cenc_default_crypt_byte_block`
    / `cenc_default_skip_byte_block` / `cenc_default_constant_iv`.
  - `pssh` (§8.1 ProtectionSystemSpecificHeaderBox) — collected at
    moov level. Each entry captures the 16-byte SystemID UUID,
    optional v1 KID list, and the DRM-system-specific opaque
    `Data` blob. Surfaced via `Demuxer::metadata()` as `pssh_<n>`
    keys with value `"<system_id_hex> <kid_count> <data_len>"`;
    structured records are reachable through the public
    `cenc::PsshBox` type for callers that downcast.
  - moof-level `pssh` (§8.1.1 — "Container: Movie (`moov`) or
    Movie Fragment (`moof`)"). pssh boxes that live directly inside
    a `moof` are collected per fragment and keyed by the enclosing
    `mfhd.sequence_number` so a downstream DRM layer can honour the
    §8.1.1 reader rule "examine all Protection System Specific
    Header boxes in the Movie Box and in the Movie Fragment Box
    associated with the sample (but not those in other Movie
    Fragment Boxes)". Surfaced via `Demuxer::metadata()` as
    `moof_pssh_<n>` keys with value
    `"systemid=<hex> seq=<mfhd_seq> kids=<n> data=<len>"`;
    structured records are reachable through the public
    `demux::MoofPsshRecord` type (one record per box in moof-walk
    order, `version` 0 + v1 with KID list both supported). A
    malformed pssh inside a moof is dropped without aborting the
    fragment, mirroring the moov-level recovery policy.
  - `senc` (§7.2 SampleEncryptionBox) — collected from every `traf`
    whose matching track carried a `tenc` default (so the
    per-sample IV width is recoverable per §7.2.3). Captures
    `flags`, the per-sample `InitializationVector`, and (when
    `UseSubSampleEncryption` is set) the
    `{BytesOfClearData, BytesOfProtectedData}` subsample map.
    Surfaced via `Demuxer::metadata()` as `senc_<n>` keys with
    value `"track=<idx> seq=<mfhd_seq> samples=<n>
    flags=0x<hex>"`; structured records are reachable through the
    public `cenc::SencBox` type.

  The standalone parsers (`cenc::parse_tenc` / `cenc::parse_pssh`
  / `cenc::parse_senc`) are public for callers that already have
  the box body in hand from another path (e.g. a non-MP4 carrier
  of CENC framing). The write side is `cenc::build_tenc_box` /
  `build_pssh_box` / `build_senc_box` — each emits a complete
  `[size][fourcc]` box whose body is the byte-exact inverse of the
  matching parser, rejecting records that would not round-trip (a
  v0 `tenc` carrying a pattern pair, a constant IV whose presence
  disagrees with the §9.1 `isProtected`/`IV_size` rule, a v0 `pssh`
  with KIDs, a `senc` with mixed per-sample IV widths or subsample
  maps under a cleared `UseSubSampleEncryption` flag, …).
  - PIFF legacy `uuid` encryption boxes (Protected Interoperable File
    Format 1.1/1.3 — the pre-CENC predecessors of `senc` / `tenc` /
    `pssh` emitted by Smooth Streaming / PlayReady-era packagers,
    carried as §4.2 extended-type boxes keyed by vendor UUIDs). All
    three usertypes are parsed and re-emitted: the `schi`-level
    TrackEncryptionBox (`cenc::PiffTencBox` — u24 `AlgorithmID`
    0 none / 1 AES-CTR / 2 AES-CBC, `IV_size`, `KID`; surfaced on
    `params.options` as `piff_algorithm_id` / `piff_iv_size` /
    `piff_kid` and per track via `Mp4Demuxer::piff_tencs`), the
    moov- and moof-level ProtectionSystemSpecificHeaderBox
    (byte-identical to a v0 `pssh` payload; `Mp4Demuxer::piff_psshes`
    / `piff_moof_psshes`, metadata `piff_pssh_<n>` /
    `piff_moof_pssh_<n>`), and the traf-level SampleEncryptionBox
    (`cenc::PiffSencBox` — inline per-sample IVs + subsample map,
    plus the PIFF-only `flags & 1` inline
    `AlgorithmID / IV_size / KID` override triple that CENC later
    replaced with `seig`; `Mp4Demuxer::piff_senc_records`, metadata
    `piff_senc_<n>`). A traf whose only sample-encryption carrier is
    the PIFF form is bridged into the standard `senc_records`
    surface (the tables are byte-compatible), and
    `PiffTencBox::to_tenc` / `scheme_decision` route legacy tracks
    into the same `CencSchemeDecision` decryption path as modern
    `cenc` / `cbc1` files; dual-branded files (both forms present)
    keep the 4CC boxes authoritative with no double-reporting. Write
    side: `cenc::build_piff_tenc_box` / `build_piff_senc_box` /
    `build_piff_pssh_box` emit complete `uuid`-wrapped boxes,
    byte-exact inverses of the parsers with the same round-trip
    rejection discipline.
- `emsg` DASH Event Message Box (ISO/IEC 23009-1 §5.10.3.3) — in-band
  timed events (SCTE-35 splice, ad markers, application events)
  carried at the top level of a media segment before the first `moof`
  they apply to. Both versions are parsed and written — v0 (strings
  first, 32-bit segment-relative `presentation_time_delta`) and v1
  (integers first, 64-bit absolute `presentation_time`) — into the
  typed `emsg::EmsgBox` (`scheme_id_uri`, `value`, `timescale`,
  `EmsgTime` presentation, `event_duration` with the `0xFFFFFFFF`
  unknown sentinel, `id`, `message_data`). The demuxer collects
  instances in file order keyed by the index of the following `moof`
  (`Mp4Demuxer::emsgs`, metadata `emsg_<n>`), and
  `Mp4Demuxer::emsg_absolute_time` resolves a v0 delta to an absolute
  presentation time by anchoring it to the earliest presentation time
  of the moof the box preceded (rescaled into the emsg timescale; v1
  passes through); the fragmented muxer
  queues them per segment via
  `FragmentedMuxer::set_next_segment_emsg`, writing them between the
  `styp` and the `moof` and counting their bytes into the `sidx`
  `referenced_size` / `ssix` metadata range. Standalone byte layer:
  `emsg::parse_emsg_box` / `build_emsg_box`.
  - Typed scheme decision router (§4.2 + §10). The four `scheme_type`
    FourCCs defined in ISO/IEC 23001-7:2016 §10 — `cenc` (AES-CTR
    full / NAL-subsample), `cbc1` (AES-CBC full / NAL-subsample),
    `cens` (AES-CTR pattern subsample), `cbcs` (AES-CBC pattern
    subsample) — are exposed as the typed `cenc::CencScheme` enum.
    The two binary axes a downstream decryptor dispatches on —
    cipher mode (CTR vs CBC, `cenc::CipherMode`) and pattern-encryption
    flag — are surfaced via `CencScheme::cipher_mode()` and
    `CencScheme::uses_pattern_encryption()`. A scheme value bundled
    with the parsed `tenc` becomes a `cenc::CencSchemeDecision` —
    the typed routing slip a future AES layer can pattern-match
    against — built via `CencSchemeDecision::new(scheme, tenc)`
    with structural validation only (the scheme's
    `required_tenc_version()` must match `tenc.version`; pattern
    schemes must carry a non-zero `(crypt_byte_block,
    skip_byte_block)` pair per §9.6). The track-default IV-supply
    discipline (§9.1) — per-sample 8/16-byte IV vs constant IV vs
    no IV when `isProtected == 0` — is recovered via
    `CencSchemeDecision::iv_supply()` as the typed `cenc::IvSupply`
    enum. The bundle is a static dispatch contract built from
    container-side bytes only; the AES execution layer that
    consumes it is `cenc_cipher::decrypt_sample_in_place`, with
    key material (looked up by KID from the named `pssh.SystemID`
    system) supplied by the caller.
    Unknown `scheme_type` FourCCs are preserved verbatim through
    `CencScheme::Unknown([u8; 4])` so a caller carrying a private
    DRM dialect can still route on its own table.
  - Typed `CencSampleEncryptionInformationGroupEntry` parser (§6).
    A `seig` sample-group entry overrides the track-default `tenc`
    parameters for a group of samples — `(crypt_byte_block,
    skip_byte_block, isProtected, Per_Sample_IV_Size, KID,
    constant_IV?)` — and is the spec's mechanism for mixing
    encrypted and unencrypted samples in one track, or for
    rotating keys per scene. `cenc::parse_seig(body)` decodes one
    entry's payload (the opaque blob the existing `sgpd`
    `grouping_type = *b"seig"` surface already preserves) into the
    typed `cenc::SeigEntry`, mirroring the validation `parse_tenc`
    applies (constant-IV size ∈ {8, 16}, per-sample IV size ∈ {0,
    8, 16}). `SeigEntry::iv_supply()` and `::uses_pattern_encryption()`
    answer the same routing questions as the track-default
    accessors but at the per-group resolution. §6's
    "clients SHALL ignore additional bytes after the fields
    defined" rule is honoured — trailing bytes from a future
    edition do not fail the parse.
  - Per-sample cipher walker (§9.4 / §9.5 / §9.6).
    `cenc::plan_sample_cipher(decision, subsamples, sample_len)`
    consumes a parsed `CencSchemeDecision` plus the per-sample
    subsample list (from `parse_senc`) and returns the ordered
    `Vec<CipherStep>` partition of the sample plaintext into
    contiguous `(offset, len, kind, iv_restart)` runs an AES layer
    iterates: `Clear` runs pass through verbatim and `Encrypted` runs
    feed the cipher mode picked by `CencSchemeDecision::cipher_mode`
    (CTR vs CBC). The walker bakes in every §10-registered
    structural rule — full-sample CTR (§9.4.2) keeps the trailing
    partial block encrypted, full-sample CBC (§9.4.3) and `§9.7`
    whole-block leave it in the clear, subsample non-pattern is
    `Clear(BytesOfClearData) + Encrypted(BytesOfProtectedData)` per
    subsample with a continuous chain across them (§9.5.1),
    subsample pattern walks `crypt_byte_block * 16` encrypted +
    `skip_byte_block * 16` clear with the trailing partial
    `crypt_byte_block` reset to clear (§9.6), and the `cbcs` IV
    restart per subsample (§9.5.1) lights up only on the first
    `Encrypted` step of each subsample for `cbcs` (not `cenc` /
    `cbc1` / `cens`). §9.5.1 invariants are enforced —
    `Σ (clear+protected) == sample_len`, no both-zero subsample,
    no subsample running past sample_len. `IvSupply::None` and
    `CencScheme::Unknown` are rejected so a caller routes through
    its own "no cipher" / private-dialect path explicitly.
  - AES-128 CTR / CBC cipher driver (§9.3 / §9.4–§9.7, module
    `cenc_cipher`). `cenc_cipher::decrypt_sample_in_place(decision,
    key, per_sample_iv, subsamples, data)` resolves the IV
    discipline from the `CencSchemeDecision` (per-sample IV
    length-checked against `tenc`; constant IV pulled from
    `tenc.default_constant_IV`; supplying both is a §9.2 error),
    builds the `CipherStep` plan, and executes it in place against
    AES-128 (the `aes` / `ctr` / `cbc` primitive crates) — all
    four §10 schemes decrypt. The §9.1 IV expansion (8-byte IV →
    bytes 0..8, bytes 8..16 zero) is `cenc_cipher::expand_iv`; the
    §9.3 counter is the low 64 bits big-endian, starting at the
    expanded-IV value and wrapping to zero without carrying into
    bytes 0..8. §9.5.1 continuity is honoured: one continuous
    keystream / cipher chain spans the concatenated protected
    runs (a partial CTR block ending one subsample's protected
    range continues in the next; `cens` skip blocks consume no
    keystream; the `cbc1` chain crosses clear gaps), while `cbcs`
    reseeds its chain from the constant IV at each subsample's
    `iv_restart` step and chains across skip runs within the
    subsample. Encrypted CBC runs that are not a multiple of 16
    bytes are rejected (§9.4.3 / §10.2 — partial blocks are never
    CBC-encrypted). The step-level engine is public as
    `cenc_cipher::decrypt_steps_in_place(mode, key, iv, steps,
    data)` for `seig`-overridden sample groups where the caller
    assembles its own plan/IV pairing. The write-side duals —
    `cenc_cipher::encrypt_sample_in_place` /
    `encrypt_steps_in_place` — encrypt plaintext samples under the
    identical §9.4–§9.7 partition (CTR is the same keystream XOR;
    CBC runs the cipher forward with the same per-`cbcs`-subsample
    IV restart and whole-block discipline), so encrypt followed by
    decrypt with the same arguments is the identity — a packager
    producing protected content uses the same routing decision the
    reader consumes. Tested against a FIPS-197
    known-answer AES block anchor, first-principles ECB-built §9.3
    keystreams (including the 64-bit counter wrap), and synthetic
    known-key round-trips for every scheme × subsample × pattern
    shape (cens 2:1 counter continuity, cbcs 1:9 stride with
    chain-over-skip + per-subsample restart, §9.7 whole-block
    audio).
- Track references (ISO/IEC 14496-12 §8.3.3, `tref`): each typed
  `TrackReferenceTypeBox` inside `trak/tref` is parsed and the
  resulting `(reference_type → track_IDs)` pairs are surfaced on
  `params.options` as `tref_<type>` keys whose value is a
  space-separated list of referenced `track_ID`s (e.g.
  `tref_chap = "3"`, `tref_subt = "10 11"`, `tref_cdsc = "2"`).
  Useful for wiring subtitle→video (`subt`), chapter (`chap`),
  content description (`cdsc`), font (`font`), hint (`hint`),
  depth / parallax auxiliary video (`vdep` / `vplx`), and hint
  dependency (`hind`) relationships. `track_ID = 0` entries
  (spec-prohibited) are dropped. The write side is
  `demux::build_tref_box(&[(reference_type, track_IDs)])`, the
  byte-exact inverse of the parser.
- Track groups (ISO/IEC 14496-12 §8.3.4, `trgr`): each
  `TrackGroupTypeBox` child inside `trak/trgr` is parsed as a
  `(track_group_type, track_group_id)` pair — the child's FourCC
  names the grouping (`msrc` is the spec-named example, for
  multi-source presentations: tracks sharing a `track_group_id`
  under the `msrc` type originate from the same source, e.g. one
  participant's audio + video in a recorded video call) and the
  32-bit `track_group_id` identifies the group within the file.
  Two tracks carrying the same `(type, id)` pair belong to the
  same group (§8.3.4.3); track groups are **not** dependency
  relationships (use `tref` for those). Each child is surfaced on
  `params.options` as `trgr_<n>` (0-based encounter index) with
  value `"<type> <id>"`. The spec leaves the door open for two
  children of the same type on one track (unlike `tref` which
  caps at one per `reference_type`) so both encounter-order copies
  are preserved. Bytes trailing the 32-bit id inside a child are
  reserved for per-`track_group_type` extensions in derived specs
  and silently ignored at this layer; a child whose `version` field
  is non-zero (§8.3.4.2 pins it to 0) is also silently skipped, so
  unknown extensions never mis-parse. Absent `trgr`, none of the
  keys are emitted. The write side is
  `demux::build_trgr_box(&[(track_group_type, track_group_id)])`.
- Track Kind (ISO/IEC 14496-12 §8.10.4, `kind`): each `KindBox`
  inside a track-level `udta` is parsed as a `(schemeURI, value)`
  pair (both NULL-terminated C strings; an absent value is allowed,
  meaning the URI alone identifies the kind). Multiple `kind` boxes
  per track are supported — the spec explicitly allows several
  schemes co-labelling the same track (e.g. one DASH role
  `urn:mpeg:dash:role:2011 main` plus one iTunes-scheme tag). Each
  entry is surfaced on `params.options` as `kind_<n>` (0-based
  encounter index); the value is the URI alone when no name
  follows, or `"URI value"` (space-separated, mirroring the
  `tref_<type>` convention) when both are present. The write side is
  `demux::build_kind_box(scheme_uri, value)`.
- Track copyright (ISO/IEC 14496-12 §8.10.2, `cprt`): each
  `CopyrightBox` inside a track-level `udta` is parsed as a typed
  record carrying a 3-letter ISO 639-2/T language code and a decoded
  notice string. The 16-bit packed language word (§8.10.2.3 — bit 15
  pad + three 5-bit characters at `(ASCII - 0x60)`) is decoded back
  to lowercase ASCII; the notice C string is UTF-8 by default and
  UTF-16BE when it opens with the byte-order mark (0xFE 0xFF), with
  the trailing NUL terminator stripped. Multiple `cprt` boxes per
  track are supported — the spec's "Quantity: Zero or more" covers
  the multilingual case (one box per language). Each record is
  surfaced on `params.options` as the pair `copyright_<n>` (the
  notice; key omitted when the notice is empty) and `copyright_<n>_lang`
  (the 3-letter tag; emitted even with an empty notice so callers can
  tell "empty notice in `eng`" from "no `cprt`"). A box body shorter
  than the 6-byte FullBox + language word minimum or an unknown
  FullBox version (§8.10.2.2 pins it to 0) is silently dropped — the
  box is informational and a malformed entry never aborts the open.
  Distinct from the 3GPP TS 26.244 `cprt` shape lumped under the
  generic file-wide metadata channel, where the language code is
  not surfaced separately. The write side is
  `demux::build_cprt_box(language, notice)`.
- Track selection (ISO/IEC 14496-12 §8.10.3, `tsel`): the optional
  `TrackSelectionBox` inside a track-level `udta` carries two
  media-selection signals — `switch_group` (signed 32-bit, §8.10.3.4)
  groups tracks that are interchangeable *during* playback (e.g.
  bitrate-adaptive renditions of the same stream) within the
  alternate group declared on `tkhd` (§8.3.2), and `attribute_list`
  (§8.10.3.5) is a list of FourCC tags drawn from the descriptive
  set (`tesc` = temporal scalability, `fgsc` / `cgsc` = SNR
  scalability, `spsc` = spatial, `resc` = region-of-interest, `vwsc`
  = view) and differentiating set (`bitr` = bitrate, `cdec` = codec,
  `lang` = language, …) describing what the track offers. Surfaced
  on `params.options` as `tsel_switch_group` (the signed integer,
  emitted even when zero so callers can tell present-but-zero from
  absent) and `tsel_attributes` (space-separated FourCCs, mirroring
  the `tref_<type>` convention; omitted when the list is empty). A
  body shorter than the 8-byte FullBox + `switch_group` minimum or
  an unknown FullBox version is silently dropped — `tsel` is
  informational and a malformed entry never aborts the open.
  Container preserves the raw FourCCs; consumer mapping (e.g. a
  player selecting by language vs. bitrate within an alternate
  group) is delegated. Absent `tsel`, no keys are emitted. The write
  side is `demux::build_tsel_box(switch_group, attribute_list)`.
- Sub tracks (ISO/IEC 14496-12 §8.14, `strk` / `stri` / `strd` /
  `stsg`): a track-level `udta` may carry zero or more `strk` Sub
  Track boxes (§8.14.3), each assigning *part* of the track to the
  same alternate / switch groups that whole tracks use (§8.3.2 /
  §8.10.3) — the mechanism for selecting among layered-codec
  alternatives (SVC / MVC temporal, spatial, SNR, or view layers)
  that don't map onto track boundaries (§8.14.1). Each `strk`'s
  mandatory `stri` (Sub Track Information, §8.14.4) carries
  `switch_group` (signed 16-bit), `alternate_group` (signed 16-bit),
  `sub_track_ID` (32-bit), and an `attribute_list[]` of FourCCs from
  §8.14.4.3's descriptive (`tesc` / `fgsc` / `cgsc` / `spsc` /
  `resc` / `vwsc`) and differentiating (`bitr` / `frar` / `nvws` /
  …) vocabulary. The mandatory `strd` (Sub Track Definition,
  §8.14.5) is walked one level for its `stsg` (Sub Track Sample
  Group, §8.14.6) children — each names a `grouping_type` shared with
  the track's `sbgp` / `sgpd` (§8.9) plus the `sgpd` description
  indices that make up the sub track. Each sub track is surfaced on
  `params.options` as `subtrack_<n>` (0-based encounter index) with
  value `"id=<sub_track_ID> switch=<switch_group> alt=<alternate_group>
  [attrs=<fourcc...>] [stsg=<grouping_type>:<idx>,<idx>;...]"` — the
  three fixed fields are always present (0 is meaningful — it
  distinguishes present-but-unassigned from a missing field), the
  `attrs=` and `stsg=` blocks are omitted when empty, and FourCCs
  with non-printable bytes fall back to 8-digit hex (matching the
  `tsel_attributes` convention). A `strk` missing its mandatory
  `stri` contributes no sub track; an unknown FullBox version on
  `stri` / `stsg`, a too-short `stri`, or a `stsg` whose declared
  `item_count` overruns the body are rejected — the boxes are
  informational and a malformed entry never aborts the open. Absent
  `strk`, no keys are emitted. The write side is
  `demux::build_strk_box(switch_group, alternate_group, sub_track_id,
  attribute_list, sample_groups)` (with `build_stri_box` /
  `build_stsg_box` exposed for the individual children).
- Hint media header (ISO/IEC 14496-12 §12.4.2, `hmhd`): a hint
  track's `minf/hmhd` HintMediaHeaderBox carries protocol-independent
  streaming statistics for the packetised stream the hint track
  describes — `maxPDUsize` / `avgPDUsize` (byte sizes of the largest /
  average Protocol Data Unit) and `maxbitrate` / `avgbitrate`
  (bits/second over any one-second window / the whole presentation),
  with a trailing reserved 32-bit word read past but not surfaced.
  Used by a streaming server to size buffers / pace delivery without
  parsing every hint sample. The four fields are surfaced on
  `params.options` as `hmhd_max_pdu_size`, `hmhd_avg_pdu_size`,
  `hmhd_max_bitrate`, and `hmhd_avg_bitrate` (decimal). The FullBox
  `version` (pinned to 0 by §12.4.2.2) and a non-zero reserved word are
  tolerated rather than dropping a usable header, matching the `vmhd`
  posture; a body shorter than the full 20 bytes is rejected (a
  truncated tail would surface noise as a bitrate). Absent `hmhd`, none
  of the keys are emitted.
- QuickTime base media information header (`minf/gmhd/gmin`): QuickTime
  carries a Base Media Information Header Atom (`gmhd`) inside `minf` in
  place of a typed media header (`vmhd` / `smhd`) for media types derived
  from the base media handler — text, timecode, music, and generic
  tracks. Its required child, the Base Media Info Atom (`gmin`), is a
  FullBox whose fixed 12-byte body carries a 16-bit `graphicsmode`
  composition (transfer) mode, a three-component 16-bit `opcolor`, a
  signed 16-bit stereo sound `balance`, and a reserved 16-bit zero. The
  `gmhd` walk resolves `gmin` past any media-specific sibling atoms
  (`text` / `tmcd` / …). The three fields are surfaced on `params.options`
  as `gmin_graphicsmode` (decimal), `gmin_opcolor` (three space-separated
  decimal components), and `gmin_balance` (signed decimal). The FullBox
  `version` / `flags` (specified as 0) are tolerated rather than dropping
  a usable atom, matching the `vmhd` posture; a body shorter than the full
  16 bytes is rejected. Public byte-exact parse/build helpers
  `demux::parse_gmin_box` / `demux::build_gmin_box` (the `gmin` atom) and
  `demux::build_gmhd_box` (a minimal `gmhd` wrapping a single `gmin`) let
  tooling recover or assemble the atom without re-running `open()`. Absent
  `gmhd`, none of the keys are emitted.
- QuickTime timecode media info (`minf/gmhd/tcmi`): a timecode track
  (media type `tmcd`) carries a Timecode Media Information Atom (`tcmi`)
  inside its `gmhd`, governing how the on-screen timecode text is
  rendered. Its FullBox body carries a 16-bit `text_font` id, a
  `text_face` style bitmask (Bold `0x01` / Italic `0x02` / Underline
  `0x04` / Outline `0x08` / Shadow `0x10` / Condense `0x20` / Extend
  `0x40`), a 16-bit `text_size` point size, 48-bit (`[u16; 3]`) `text` and
  `background` RGB colours, and a Pascal-string `font_name`. The `gmhd`
  walk resolves both `gmin` and `tcmi` (each the first parseable instance
  wins). Surfaced on `params.options` as `tcmi_text_font` / `tcmi_text_face`
  / `tcmi_text_size` (decimal), `tcmi_text_color` / `tcmi_background_color`
  (three space-separated 16-bit components), and `tcmi_font_name` (omitted
  when empty). A body shorter than the 22-byte fixed prefix is rejected; a
  `font_name` length that overruns the body is clamped to the bytes
  present rather than dropping the atom. Public byte-exact
  `demux::parse_tcmi_box` / `demux::build_tcmi_box` round-trip the atom.
  Absent `tcmi`, none of the keys are emitted.
- QuickTime timecode sample description (`stsd` `tmcd` entry): a timecode
  track (media type `tmcd`) carries a single `tmcd` sample entry defining
  how its timecode samples are interpreted. After the shared 8-byte
  sample-entry preamble: a reserved u32, a 32-bit `flags` word (Drop-frame
  `0x01` / 24-hour-max `0x02` / Negative-OK `0x04` / Counter `0x08`), a
  32-bit `timescale`, a 32-bit `frame_duration`, and an 8-bit
  `number_of_frames`. Dispatched by FourCC (the `tmcd` handler maps to the
  Data media type). Surfaced on `params.options` as `tmcd_flags` (decimal),
  the decoded booleans `tmcd_drop_frame` / `tmcd_24hour_max` /
  `tmcd_negative_ok` / `tmcd_counter`, and `tmcd_timescale` /
  `tmcd_frame_duration` / `tmcd_number_of_frames` (decimal). The
  `TmcdSampleEntry` record's `drop_frame()` / `twenty_four_hour_max()` /
  `negative_times_ok()` / `counter()` helpers decode the flag word. Public
  byte-exact `demux::parse_tmcd_sample_entry_box` /
  `demux::build_tmcd_sample_entry` round-trip the entry. Absent a `tmcd`
  entry, none of the keys are emitted.
- QuickTime text sample description (`stsd` `text` entry): a QuickTime
  text track (media type `text`) carries a `text` sample entry defining
  how its text samples are drawn. After the shared 8-byte preamble: a
  32-bit `display_flags` word (Don't-auto-scale `0x02` / Use-movie-bg
  `0x08` / Scroll-in `0x20` / Scroll-out `0x40` / Horizontal-scroll
  `0x80` / Reverse-scroll `0x100` / Continuous-scroll `0x200` /
  Drop-shadow `0x1000` / Anti-alias `0x2000` / Key-text `0x4000`), a
  signed 32-bit `text_justification` (0 left / 1 centered / -1 right), a
  48-bit `background_color`, a 64-bit `default_text_box` (top/left/bottom/
  right), a `font_number`, `font_face` style, a 48-bit `foreground_color`,
  and a Pascal-string `text_name` (the font name). The structured fields
  are surfaced on `params.options` as `text_display_flags` /
  `text_justification` / `text_background_color` / `text_foreground_color`
  / `text_default_text_box` / `text_font_number` / `text_font_face` /
  `text_font_name` (font name omitted when empty), while the raw
  post-preamble bytes remain available as `params.extradata`. Public
  byte-exact `demux::parse_text_sample_entry_box` /
  `demux::build_text_sample_entry` round-trip the entry. Absent a
  structured `text` entry, none of the keys are emitted.
- QuickTime track load settings (`trak/load`): a QuickTime `load` atom
  indicates how a reader should preload and play the track. Its plain-Box
  16-byte body carries `preload_start_time`, `preload_duration` (`-1` =
  to end of track), `preload_flags` (preload-always `1` / preload-if-
  enabled `2`), and `default_hints` (double-buffer `0x0020` / high-quality
  `0x0100`), all in the movie timescale. The `LoadSettingsBox` record's
  `preload_always()` / `preload_if_enabled()` / `double_buffer()` /
  `high_quality()` helpers decode the flag / hint words. Surfaced on
  `params.options` as `load_preload_start_time` / `load_preload_duration`
  / `load_preload_flags` / `load_default_hints` (decimal) plus the decoded
  booleans `load_preload_always` / `load_preload_if_enabled` /
  `load_double_buffer` / `load_high_quality`. Public byte-exact
  `demux::parse_load_settings_box` / `demux::build_load_settings_box`
  round-trip the atom. Absent `load`, none of the keys are emitted.
- Hint sample entries (ISO/IEC 14496-12 §9.1.2 / §9.3.3.2 / §9.4): a
  hint track's `stsd` entry is decoded when it is an RTP server (`rtp `),
  SRTP (`srtp`), RTP reception (`rrtp`), or RTCP reception (`rtcp`)
  entry — a shared body (`maxpacketsize` + the `additionaldata` boxes
  `tims` timescale, `tsro` time offset, `snro` sequence offset, and for
  `srtp` the `srpp` SRTPProcessBox) surfaced as `rtp_hint_format`,
  `rtp_hint_max_packet_size`, `rtp_hint_timescale`,
  `rtp_hint_time_offset`, `rtp_hint_sequence_offset`, and
  `rtp_hint_srtp` — or an MPEG-2 TS server (`sm2t`) / reception (`rm2t`)
  entry, whose per-TS-packet wrapper byte counts and precomputed-only
  flag surface as `m2t_hint_format`, `m2t_hint_preceding_bytes`,
  `m2t_hint_trailing_bytes`, and `m2t_hint_precomputed`. The full typed
  records (with parse + build round-trip) live in the `hint` module.
- Hint statistics (ISO/IEC 14496-12 §9.1.5, `hinf`): a hint track's
  `udta/hinf` Hint Statistics Box is decoded into delivery totals — the
  `trpy` / `nump` / `tpyl` (and `totl` / `npck` / `tpay` u32 variants)
  byte/packet counts, `dmed` / `dimm` / `drep` media/immediate/repeated
  byte totals, `maxr` max-rate windows, `pmax` largest packet, and
  `payt` payload-ID rtpmap entries — surfaced as `hinf_bytes_sent`,
  `hinf_packets_sent`, `hinf_payload_bytes`, `hinf_media_bytes`,
  `hinf_immediate_bytes`, `hinf_repeated_bytes`, `hinf_largest_packet`,
  `hinf_maxr_count`, and `hinf_payload_count` (absent sub-boxes omit
  their keys). Full typed record + parse/build in the `hint` module.
- FD (File Delivery) item information (ISO/IEC 14496-12 §8.13): a
  file-level `meta`'s `fiin` FDItemInformationBox — the `paen` partition
  entries (`fpar` File Partition + optional `fecr` FEC Reservoir + `fire`
  File Reservoir boxes), plus optional `segr` FD session-group and `gitn`
  group-name boxes — is parsed into `MetaItems::fiin` and summarised as
  `meta_fiin_partitions` / `meta_fiin_session_groups` /
  `meta_fiin_group_names`. The full typed records (with parse + build
  round-trip, incl. the `feci` FEC Information Box, §9.2.4.7) live in the
  `fd` module.
- Additional metadata container (ISO/IEC 14496-12 §8.11.7 / §8.11.8,
  `meco` / `mere`): a file-level `meco` AdditionalMetadataContainerBox is
  parsed into a `MecoBox` carrying its additional `meta` boxes (each a
  fully-decoded `MetaItems` with a distinct handler type) plus the `mere`
  MetaboxRelationBoxes describing how same-level `meta` boxes relate,
  surfaced as `meco_meta_count` / `meco_meta_<n>` / `meco_relation_count`
  / `meco_relation_<n>`. Reachable via `Mp4Demuxer::meco()`.
- Composition-to-decode (ISO/IEC 14496-12 §8.6.1.4, `cslg`): a
  track's `stbl/cslg` CompositionToDecodeBox documents the
  composition↔decode timeline relationship implied by a signed
  (v1) `ctts` — the DTS shift that guarantees `CTS ≥ DTS`, the
  least / greatest composition offsets, and the composition
  start / end times. Both v0 (32-bit) and v1 (64-bit) layouts are
  read (widened to `i64`). The five fields are surfaced on
  `params.options` as `cslg_composition_to_dts_shift`,
  `cslg_least_decode_to_display_delta`,
  `cslg_greatest_decode_to_display_delta`,
  `cslg_composition_start_time`, and `cslg_composition_end_time`
  (decimal strings in the media timescale; `composition_end_time = 0`
  means "unknown" per §8.6.1.4.3). Absent `cslg`, none of the keys
  are emitted.
- Shadow sync samples (ISO/IEC 14496-12 §8.6.3, `stsh`): a track's
  `stbl/stsh` ShadowSyncSampleBox is an optional seek hint — a table
  of `(shadowed_sample_number, sync_sample_number)` pairs naming a
  sync sample (key frame) that can be decoded in place of a non-sync
  sample when seeking to or before it. Each pair is surfaced on
  `params.options` as `stsh_<n>` (0-based encounter index) with value
  `"shadowed sync"` (both 1-based sample numbers, space-separated). The
  table is purely a seek optimisation — it is ignored in normal
  forward play and a track decodes correctly without it. Absent
  `stsh`, none of the keys are emitted.
- Sample degradation priority (ISO/IEC 14496-12 §8.5.3, `stdp`): a
  track's `stbl/stdp` DegradationPriorityBox is an optional per-sample
  table of 16-bit `priority` values, one per sample (the
  `sample_count` is implicit from `stsz` / `stz2`, mirroring `sdtp`).
  The exact meaning and value range of `priority` are owned by
  derived specifications (§8.5.3.1 / §8.5.3.3 "Specifications derived
  from this define the exact meaning and acceptable range of the
  `priority` field"), so the container preserves the raw u16 without
  interpreting it. The demuxer surfaces a small summary on
  `params.options` rather than the per-sample table (which would
  dominate the options map for a typical track) — four keys per
  track-with-`stdp`: `stdp_count` (total entries), `stdp_min` /
  `stdp_max` (value spread), and `stdp_sum` (a u64 — a u16 priority ×
  2^32 samples fits comfortably; consumers compute the mean from
  `sum / count`). A renderer dropping samples under bitrate / CPU
  pressure consults the carrying spec for the priority ordering.
  Absent `stdp`, none of the keys are emitted.
- Sample padding bits (ISO/IEC 14496-12 §8.7.6, `padb`): a track's
  `stbl/padb` PaddingBitsBox is an optional table recording, per
  sample, how many bits at the tail of the sample's last byte are
  padding (a value in `0..=7`). On the wire two samples share a byte:
  each nibble is `bit(1) reserved=0; bit(3) pad`. Unlike `sdtp` /
  `stdp` the box declares its own `sample_count` (independent of
  `stsz` / `stz2`), so the table is self-contained — the trailing
  unused nibble when `sample_count` is odd is dropped during parse.
  The reserved high bit of each nibble (required zero by §8.7.6.2) is
  masked off so a producer slip on the reserved bit does not corrupt
  the surfaced pad count. The demuxer exposes a summary on
  `params.options` rather than the per-sample table — four keys per
  track-with-`padb`: `padb_count` (total entries), `padb_max` (largest
  pad count seen, `0..=7`), `padb_nonzero_count` (samples whose pad
  count is non-zero — the count that actually matters to a bitstream
  consumer; an all-zero `padb` means the track is byte-aligned), and
  `padb_hist` (eight-bucket histogram `n0:n1:n2:n3:n4:n5:n6:n7` where
  `nK` is the number of samples whose pad count is `K`, decimal). The
  histogram fully captures the value distribution in one short string;
  consumers can recover any aggregate without scanning. Absent `padb`,
  none of the keys are emitted.
- Sample dependency hints (ISO/IEC 14496-12 §8.6.4, `sdtp`): a
  track's `stbl/sdtp` SampleDependencyTypeBox is a per-sample table
  of four 2-bit fields — `is_leading`, `sample_depends_on`,
  `sample_is_depended_on`, `sample_has_redundancy` — packed one
  byte per sample (the `sample_count` is implicit from `stsz` /
  `stz2`). The table feeds trick-mode playback (drop disposable
  samples on fast-forward) and refines random-access roll-forward
  (a sample marked `sample_depends_on = 2` is an I-picture without
  needing the `stss` to mark it). The raw per-sample 2-bit values
  are decoded and stored on the track; the demuxer surfaces a small
  summary on `params.options` as five keys — `sdtp_count`,
  `sdtp_leading_count` (samples with `is_leading ∈ {1, 3}`),
  `sdtp_independent_count` (samples with `sample_depends_on = 2`),
  `sdtp_disposable_count` (samples with `sample_is_depended_on = 2`),
  and `sdtp_redundant_count` (samples with `sample_has_redundancy =
  1`). Absent `sdtp`, none of the keys are emitted (the demuxer
  falls back to `stss` for keyframe detection, as before).
- Multiple sample descriptions (ISO/IEC 14496-12 §8.5.2, `stsd`):
  every `SampleEntry` in the box is now parsed, not just the first.
  Entry `[0]` still drives active decode dispatch (its FourCC is the
  stream's resolved `codec`), and its codec-specific tail (audio /
  video preamble + child config boxes) is parsed as before. The
  additional entries — present when a track switches description
  mid-stream via a per-chunk `stsc.sample_description_index ≥ 2` or a
  fragment's `tfhd` / `trex` `sample_description_index` — are recorded
  with their FourCC and §8.5.2.2 `data_reference_index`. When
  `entry_count > 1` the demuxer surfaces them on `params.options`:
  `stsd_count` (total entries) plus `stsd_<n>` for each entry, where
  `<n>` is the **1-based** index matching the spec's
  `sample_description_index` (so a `stsc` / `tfhd` index value `k`
  looks up directly as `stsd_<k>`). Each value is
  `<fourcc> dref=<data_reference_index>`. A single-description track
  (the overwhelming common case) emits none of these keys — the active
  `codec` already carries that information. A declared `entry_count`
  larger than the bytes actually present stops at what could be read
  rather than failing the box or inventing entries.
- Data references (ISO/IEC 14496-12 §8.7.1–2, `dinf` / `dref` /
  `url ` / `urn `): a track's `minf/dinf/dref` DataReferenceBox is the
  table of media-data locations that every sample entry's 1-based
  `data_reference_index` (§8.5.2.2) indexes into — it declares whether a
  description's samples are self-contained in this file or stored in an
  external resource. Each `DataEntryBox` is a `url ` (with the
  §8.7.2.3 self-contained flag, or a NULL-terminated `location` URL when
  external) or a `urn ` (a NULL-terminated `name` plus an optional
  `location`); a non-`url `/`urn ` child is non-conforming and dropped.
  The overwhelmingly common single self-contained `url ` case is
  surfaced compactly on `params.options` as `dref_self_contained = "true"`
  with no per-entry keys (a one-lookup "no external resources" check).
  When the table has more than one entry, or any entry is *not*
  self-contained (a split-source track), the full table surfaces:
  `dref_count` (total entries), `dref_self_contained` ("true" only when
  *every* entry is self-contained), and `dref_<n>` (1-based, matching
  `data_reference_index`) = `<kind> self=<true|false>[ name=<urn>]
  [ loc=<url>]`. A forged `entry_count` cannot over-allocate (the
  smallest child is its 8-byte box header) and a child overrunning the
  body ends the walk at what was read; an unknown FullBox version is
  tolerated. A malformed `dref` is dropped without failing the `minf`
  parse (the file still demuxes against the single-source default).
  Absent / unparseable `dref`, none of the keys are emitted.
- Sample groups (ISO/IEC 14496-12 §8.9, `sbgp` + `sgpd`): a track's
  `stbl/sbgp` (SampleToGroupBox §8.9.2) run-length map and
  `stbl/sgpd` (SampleGroupDescriptionBox §8.9.3) per-group entries
  are parsed. Several of each are accumulated — one pair per
  `grouping_type` (`roll`, `rap `, `sync`, `alst`, `prol`, …). Each
  `sbgp` is surfaced on `params.options` as `sbgp_<n>` (0-based
  encounter index): the grouping type, an optional `param=<P>` (v1
  `grouping_type_parameter`), then space-separated `count:index`
  run-length pairs (`group_description_index` 0 = "no group of this
  type"; an index ≥ 0x10001 is a movie-fragment-local reference per
  §8.9.4, kept verbatim — the demuxer does not resolve fragment-local
  groups). Each `sgpd` is surfaced as `sgpd_<n>`: the grouping type,
  an optional `default=<D>` (v2 `default_sample_description_index`),
  then the per-group entry payloads as lowercase hex. Entry sizing
  honours §8.9.3.2 (v1 fixed `default_length`, v1 per-entry
  `description_length`, or the v0 deprecated no-length-signalling case
  captured as one combined blob). The entry payloads are
  grouping-type-specific and **not** interpreted by the container —
  they are surfaced verbatim for a layer that knows the
  `grouping_type` semantics. Absent both boxes, none of the keys are
  emitted.
- Typed §10 sample-group description entries (`sample_group_entries`
  module): a typed interpretation layer over the opaque `sgpd` entry
  blobs above, covering every `grouping_type` the **base** ISO/IEC
  14496-12 standard defines in §10 — `roll` / `prol` `RollRecoveryEntry`
  (signed `roll_distance`, §10.1.1), `rash` `RateShareEntry` (the
  single- and multi-operation-point wire shapes keyed by
  `operation_point_count`, §10.2.2), `alst` `AlternativeStartupEntry`
  (the variable `roll_count`-long `sample_offset[]` array plus the
  optional output-rate tail read "until the end of the structure",
  §10.3.2), `rap ` `VisualRandomAccessEntry`
  (`num_leading_samples_known` + 7-bit `num_leading_samples`, §10.4.2),
  `tele` `TemporalLevelEntry` (`level_independently_decodable`,
  §10.5.2), and `sap ` `SAPEntry` (`dependent_flag` + 4-bit `SAP_type`,
  §10.6.2). Each type has a `parse_*` decoder and a `build_*` builder
  that round-trip byte-exact; `decode_sample_group_entry(grouping_type,
  blob)` is the single typed dispatch point — it routes a
  `(grouping_type, blob)` pair (the same per-entry bytes the `sgpd_<n>`
  metadata renders as hex) to the matching parser and returns
  `Ok(Some(SampleGroupEntry))`, `Ok(None)` for a grouping type the base
  spec does not define (a codec-binding type like `sync`, or the CENC
  `seig` — handled by `cenc::parse_seig`), so a caller keeps the
  verbatim blob for those, and `Err(_)` only when a recognised §10 type
  carries a malformed payload. Bit-packed single-byte entries ignore
  reserved bits on read (§10.6.3 "allow and ignore reserved") and mask
  sub-byte fields to their declared widths on build; the parsers
  tolerate trailing bytes from a future edition except where the tail
  carries meaning (`alst`'s output-rate pieces, `rash`'s point list).
  This mirrors the `seig` precedent — typed grouping-type interpretation
  layered above the container boundary, leaving the demuxer's opaque-blob
  `sgpd_<n>` surface unchanged.
- Compact sample-to-group (ISO/IEC 14496-12:2020 §8.9.5, `csgp`): the
  compact alternative to `sbgp` is parsed. The `FullBox.flags` field is
  overloaded to carry three 2-bit width selectors (`index_size_code`,
  `count_size_code`, `pattern_size_code`, each mapped to a field width
  via `width = 4 << code` → 4/8/16/32 bits) plus a
  `grouping_type_parameter_present` bit (bit 6) and an
  `index_msb_indicates_fragment_local_description` bit (bit 7). The
  body's variable-width fields are bit-packed (no byte alignment between
  4-/8-bit fields) and read MSB-first. The §8.9.5 constraint that
  `pattern_size_code` and `count_size_code` must agree on whether the
  4-bit width (code 0) is used is enforced on both sides: a box that
  mixes 4-bit and non-4-bit between the two is rejected by the parser,
  and the builder promotes a 4-bit code off code 0 if the other would be
  wider so it never emits the invalid mix. The decoded body is a
  `pattern_count`-long array of
  `(pattern_length, sample_count)` followed by the per-pattern
  `sample_group_description_index` run. When bit 7 is set (legal only in
  a `traf`), the most-significant bit of each index — at the field's
  on-disk width — is a fragment-local-vs-global `sgpd` source selector
  rather than part of the index value; `CsgpBox` records the flag and the
  index field width (`index_field_bits`), and
  `CsgpPattern::resolve_index(n, flag, bits)` splits a stored index into
  a `CsgpResolvedIndex { fragment_local, value }` while the raw indices
  stay verbatim. Each `csgp` is accumulated and surfaced on
  `params.options` as `csgp_<n>`: the grouping type, an optional
  `param=<P>`, an optional `fraglocal` marker (bit 7 set), then one
  `count*idx0,idx1,…` token per pattern (`count` = `sample_count`, the
  index list = the pattern's per-sample indices; 0 = "no group",
  fragment-local high-bit kept verbatim). It shares `grouping_type` with
  the matching `sgpd_<m>`. Absent `csgp`, no keys are emitted. The
  structured record is reachable via the public
  `oxideav_mp4::demux::parse_csgp_box(&[u8])` entry point (typed
  `CsgpBox` / `CsgpPattern` / `CsgpResolvedIndex`) for tooling holding
  the box body; the write side is `sample_groups::build_csgp` (see Muxer
  below). `CsgpBox::resolve_samples(total_samples)` materialises the
  compact patterns into one resolved index *per sample* in decoding order
  — the same per-sample view `sbgp` already gives: each pattern's index
  run is cycled across its `sample_count` (the cycle may end mid-pattern),
  trailing samples not covered by any pattern take the `sgpd` default
  (surfaced as `value == 0`, the "no group" sentinel the caller swaps for
  the box's `default_group_description_index`), a `sample_count` sum that
  overruns the track is clamped to `total_samples`, and every emitted
  index is split through the bit-7 fragment-local-vs-global MSB
  convention. An empty-index pattern maps nothing rather than panicking.
- Sub-sample information (ISO/IEC 14496-12 §8.7.7, `subs`): a track's
  `stbl/subs` SubSampleInformationBox is an optional sparse table
  describing how selected samples decompose into smaller,
  semantically-meaningful sub-samples (e.g. NAL units / parameter sets
  for H.264 per ISO/IEC 14496-15, or arbitrary segment boundaries for
  codecs that define their own sub-sample contract). Each entry carries
  a sample-number delta from the previous entry, then a list of
  `(subsample_size, subsample_priority, discardable,
  codec_specific_parameters)` rows. Version 0 stores `subsample_size`
  as 16-bit; version 1 widens it to 32-bit (both layouts are read and
  normalised to `u32`). `flags` distinguishes co-resident `subs` boxes
  with different per-codec semantics (§8.7.7.1). The container
  preserves the carried codec's interpretation of
  `subsample_priority` / `discardable` / `codec_specific_parameters`
  verbatim — those small ints are opaque at this layer. Each `subs`
  encountered on a track is surfaced on `params.options` as
  `subs_<n>` (0-based encounter index); the value starts with
  `"v<version> flags=<f>"` and is followed by one space-separated
  `delta=<d>[:size,priority,discardable,csp[;...]]` block per entry
  (decimal for everything except `csp`, which is lowercase 8-digit
  hex). The trailing colon and per-sub-sample list are omitted when an
  entry has `subsample_count = 0`. Absent `subs`, no keys are emitted.
  The typed records (`demux::SubsBox` / `SubsEntry` / `SubSampleEntry`)
  are public, with a `demux::parse_subs_box` decoder and a byte-exact
  `demux::build_subs_box` builder.
- Sample auxiliary information sizes + offsets (ISO/IEC 14496-12
  §8.7.8–9, `saiz` + `saio`): a track's `stbl/saiz` + `stbl/saio` pair
  documents where per-sample auxiliary-information records live in the
  file, keyed by `(aux_info_type, aux_info_type_parameter)`. The most
  common consumer is CENC: when `senc` is absent, per-sample IVs +
  subsample maps (ISO/IEC 23001-7) are carried as an
  auxiliary-information stream of type `cenc` / `cbc1` / `cens` /
  `cbcs`, and the `saiz`+`saio` pair points to the bytes in the mdat.
  Both versions (v0 32-bit / v1 64-bit `saio` offsets) are read; the
  optional `aux_info_type` block (gated by `flags & 1`) is captured
  when present and surfaced as `None`/`None` otherwise so callers can
  apply §8.7.8.3's implied-value rule against the sample-entry FourCC
  / sinf scheme themselves. `saiz.default_sample_info_size` non-zero
  collapses the per-sample table; v1 `saio` offsets that exceed 32
  bits round-trip as `u64`. Each `saiz` / `saio` encountered on a
  track is surfaced on `params.options` as `saiz_<n>` / `saio_<n>`
  (0-based encounter index):
  - `saiz_<n> = "[type=<fourcc>] [param=<P>] default_size=<D> count=<N> [sizes=<s0>,<s1>,…]"`
  - `saio_<n> = "v<version> [type=<fourcc>] [param=<P>] offsets=<o0>,<o1>,…"`

  The `type=` / `param=` blocks are omitted when the FullBox `flags &
  1` bit was zero on disk; the `sizes=` block is omitted when
  `default_sample_info_size != 0`. Offsets are decimal; in `stbl` they
  are absolute file positions. For movie-fragment carriage (§8.8.14)
  the parser also surfaces a per-`traf` summary as `frag_sai_<n>`
  through `Demuxer::metadata()` (`"track=<t> seq=<s> saiz=<n>
  saio=<m>"`), and the structured per-fragment records (with offsets
  preserved as `tfhd.base_data_offset`-relative per §8.8.14, plus the
  resolved `base_data_offset` itself on each `SaiRecord`) are
  reachable through the public `Mp4Demuxer::sai_records()` accessor on
  the demuxer (downcast). For the `senc`-less CENC carriage — aux
  info in the mdat located only by `saiz`+`saio` —
  `Mp4Demuxer::resolve_sai_aux_info()` fetches each fragment's
  contiguous run from the input, parses the per-sample cells (IV of
  the track's `tenc` width, then `u16` subsample count + `(u16, u32)`
  runs when the cell exceeds the IV; each cell must consume its
  declared size exactly), and appends synthesised records to
  `senc_records()` — so a decryption layer replaying `senc_records`
  consumes both carriages identically. Conservative skips: fragments
  that already have a `senc` (parsed boxes stay authoritative), tracks
  without `tenc`, non-§10 explicit `aux_info_type`s, multi-offset
  `saio` (the per-trun split), totals over 16 MiB, runs past EOF, and
  cells that don't parse. Absent `saiz` / `saio`, no keys are emitted
  and `sai_records()` is empty. The typed records (`demux::SaizBox` /
  `SaioBox`) are public, with `demux::parse_saiz_box` / `parse_saio_box`
  decoders and byte-exact `demux::build_saiz_box` / `build_saio_box`
  builders.
- Fragment-local sample groups (ISO/IEC 14496-12 §8.9.2 / §8.9.3 /
  §8.9.5 inside `traf`): a movie fragment may carry its own `sgpd`
  description table plus `sbgp` / `csgp` per-sample maps, so a
  fragment can declare **fragment-local** group descriptions and map
  its samples into either those or the `trak`-level (global) ones.
  The `csgp` bit-7 `index_msb_indicates_fragment_local_description`
  flag — whose whole purpose is this `traf` case (§8.9.5 makes it legal
  only here) — then selects the source per index. Each `traf`'s
  sample-group boxes are parsed verbatim (the same `parse_sbgp` /
  `parse_sgpd` / `parse_csgp` the `stbl`-level surface uses) and
  collected into a `TrafSampleGroupRecord` keyed by `(track_idx,
  moof_sequence)`. A per-`traf` summary is surfaced through
  `Demuxer::metadata()` as `frag_sample_group_<n>` (`"track=<t>
  seq=<s> sgpd=<n> sbgp=<m> csgp=<k>"`); the structured records (typed
  `SbgpBox` / `SgpdBox` / `CsgpBox`, on-wire values preserved — the
  most common use is CENC `seig` key rotation across a fragment's
  samples) are reachable through the public
  `Mp4Demuxer::traf_sample_groups()` accessor (downcast). The boxes do
  not disturb the `trun` sample walk. Absent fragment-local sample
  groups, no keys are emitted and `traf_sample_groups()` is empty.
- Producer reference time (ISO/IEC 14496-12 §8.16.5, `prft`): a
  top-level FullBox carrying a UTC wall-clock instant in NTP 64-bit
  format (RFC 5905 — high 32 bits = seconds since 1900-01-01 UTC,
  low 32 bits = fractional seconds) correlated with a media time on
  one reference track's media clock. Used by low-latency DASH / CMAF
  live streams so a consumer can match production wall-clock against
  media presentation time (and bound buffer occupancy without
  out-of-band timing signals). Each `prft` encountered during the
  top-level walk is surfaced on `Demuxer::metadata()` as `prft_<n>`
  (0-based file order); the value is three space-separated decimal
  integers `"reference_track_ID ntp_timestamp media_time"`. Both v0
  (32-bit `media_time`) and v1 (64-bit `media_time`) layouts are
  read; v1 `media_time` is widened to `u64` so callers see one type
  regardless. The 24-bit FullBox `flags` field — `0` in the 2015
  edition, named annotation bits in the 2022 edition (`encoder_input_output`
  0x1, `finalization_time` 0x2, `file_write_time` 0x4,
  `arbitrary_association` 0x8, the combined `realtime_offset` mask 0x18)
  describing what the NTP time represents — is captured verbatim and,
  when any bit is set, appended to the surfaced value as trailing
  space-separated name tokens after the three integers (the integer
  prefix stays backward-compatible). Absent `prft`, no keys are
  emitted. The structured record is also reachable via the public
  `oxideav_mp4::demux::parse_prft_box(&[u8])` entry point for tooling
  that wants the typed `PrftRecord` (`reference_track_id`,
  `ntp_timestamp`, `media_time`, `version`, `flags`) directly, with
  `is_encoder_input_output()` / `is_finalization_time()` /
  `is_file_write_time()` / `is_arbitrary_association()` /
  `is_realtime_offset()` accessors for the 2022 flag bits. A standalone
  `demux::build_prft_box(&PrftRecord)` builder (byte-exact inverse,
  v0/v1) complements the fragmented muxer's per-segment `prft` emission.
- Progressive download information (ISO/IEC 14496-12 §8.1.3, `pdin`): a
  top-level `FullBox(version = 0, flags = 0)` whose body is a sequence
  of `(rate, initial_delay)` u32 pairs (big-endian) — for each effective
  download `rate` (bytes/second) the box hints the suggested initial
  playback `initial_delay` (milliseconds) that lets the rest of the
  file arrive ahead of its playback deadline (§8.1.3.3). A receiver
  estimates its observed throughput, finds the bracketing pair, and
  linearly interpolates the delay (or extrapolates from the first /
  last entry when the observed rate sits outside the recorded range).
  §8.1.3.1 fixes quantity at zero or one per file and recommends it
  be placed as early as possible; the top-level walker captures the
  first instance and ignores any subsequent copies. The parsed table
  is surfaced on `Demuxer::metadata()` as `pdin_count` (total number of
  pairs, decimal) plus `pdin_<n>` (one per pair, `"rate initial_delay"`
  decimal space-separated, 0-based in file order); an explicitly empty
  box (preamble only, zero pairs — a producer signalling "no hints
  available") emits `pdin_count = 0` and no `pdin_<n>` keys. Absent
  `pdin`, none of the keys are emitted (the demuxer signals "no box"
  by omission rather than by a zero count). The structured record is
  also reachable via the public
  `oxideav_mp4::demux::parse_pdin_box(&[u8])` entry point for tooling
  that already has the box's payload bytes in hand (a DASH packager,
  a manifest emitter, a fixture validator), and via
  `Mp4Demuxer::pdin_entries()` (downcast) for callers holding the
  demuxer trait object. A body whose post-preamble length is not a
  multiple of 8 (one u32 pair per entry) is rejected outright per
  §8.1.3.2 — silently rounding to the nearest pair would mask a
  producer-side framing bug; a body shorter than the 4-byte FullBox
  preamble likewise fails the open. The version byte is tolerated even
  if the producer wrote a non-zero value (the spec pins it to 0 but
  the payload layout is unambiguous), matching `parse_padb` /
  `parse_stdp` posture for FullBox version-bit slips. The write side is
  `demux::build_pdin_box(&PdinRecord)`, the byte-exact inverse.
- Level assignment (ISO/IEC 14496-12 §8.8.13, `leva`): a `FullBox(0, 0)`
  inside `mvex` whose body opens with `unsigned int(8) level_count`
  and is followed by `level_count` per-level entries. Each entry maps
  one fragment level to a `track_id` (u32) with a `padding_flag` (top
  bit of the packed §8.8.13.2 byte) and a 7-bit `assignment_type`
  discriminator: 0 selects a sample grouping by `grouping_type` (u32),
  1 adds `grouping_type_parameter` (u32), 2/3 carry no further tail
  (level by track / by track-subsegment), 4 names a `sub_track_id`
  (u32) for sub-track scope. Levels specify subsets of subsequent
  movie fragments — samples mapped to level `n` may depend on any
  level `m ≤ n` but never on level `p > n` (§8.8.13.1). The §8.8.13
  level table cannot be specified for the initial movie; the box
  applies to all moof fragments that follow. In DASH (ISO/IEC 23009-1)
  each subsegment indexed by a `sidx` (§8.16.3) is a "fraction" and
  data for each level shall appear contiguously within it in
  increasing level order; `padding_flag = 1` declares that a
  conforming fraction can be formed by concatenating any positive
  integer number of levels and padding the last `mdat` to its
  declared size. §8.8.13.1 fixes quantity at zero or one per file;
  the `mvex` walker captures the first instance and ignores any
  subsequent copies. The parsed table is surfaced on
  `Demuxer::metadata()` as `leva_count` (total entry count, decimal)
  plus `leva_<n>` per-entry strings of the shape `"<track_id>
  pad=<0|1> at=<assignment_type> [grouping_type=<u32>]
  [grouping_type_parameter=<u32>] [sub_track_id=<u32>]"` — the
  trailing tokens are emitted only when their `assignment_type`
  variant uses them. The structured record is also reachable via the
  public `oxideav_mp4::demux::parse_leva_box(&[u8])` entry point for
  tooling that already has the box's payload bytes in hand (a DASH
  packager, a manifest emitter, a scalable-bitstream layer picker),
  and via `Mp4Demuxer::leva_entries() -> Option<&[LevaEntry]>`
  (downcast) for callers holding the demuxer trait object. A
  truncated entry header (less than 5 bytes for `track_id` +
  padding/assignment) or a truncated variant tail is rejected at
  parse time — a partial table would lie about which levels exist.
  A malformed `leva` reaching `parse_mvex` is dropped silently so a
  producer slip cannot brick `open()` (the box is informational —
  playback proceeds without level scoping). The §8.8.13.3 minimum
  `level_count ≥ 2` is **not** enforced (the demuxer carries
  whatever the producer wrote so a validator can flag the short
  table). Reserved `assignment_type` values (> 4) are surfaced as
  5-byte header entries with the variant-specific fields zero — the
  spec leaves their tail undefined so consuming any extra bytes would
  desynchronise the loop. The version byte is tolerated even if the
  producer wrote a non-zero value, matching `parse_pdin` / `parse_padb`
  / `parse_stdp` posture for FullBox version-bit slips.
- Track extension properties (ISO/IEC 14496-12 §8.8.15, `trep`): a
  `FullBox(0, 0)` inside `mvex` whose body opens with
  `unsigned int(32) track_id` and is followed by "any number of boxes"
  (§8.8.15.2) — e.g. an `assp` (Alternative Startup Sequence Properties
  Box, §8.8.16). The box documents or summarises characteristics of one
  track in the subsequent movie fragments. §8.8.15.1 fixes quantity at
  zero or more per `mvex` (zero or one per track); the `mvex` walker
  collects every instance in file order. The nested child boxes are
  recorded by type + payload length (`TrepChild`), and the one child the
  base spec defines here — `assp` (Alternative Startup Sequence
  Properties Box, §8.8.16) — is additionally decoded into a typed
  `AsspRecord` on `TrepChild::assp`; any other child stays opaque,
  leaving its semantics to a downstream consumer that recognises it. Each
  `trep` is surfaced on `Demuxer::metadata()` as `trep_<n>` (0-based file
  order) with value `"<track_id> children=<k>[ <fourcc>...]"` — the track
  ID, the child count, and each child's four-character type in order. A
  cleanly-decoded `assp` child appends its `min_initial_alt_startup`
  offset(s) after the `assp` token: `assp(off=<i>)` for v0, or
  `assp(<grouping_type_parameter>:<offset> ...)` for v1. The structured
  record is reachable via the public
  `oxideav_mp4::demux::parse_trep_box(&[u8])` entry point (for tooling
  holding the box's payload bytes) and via
  `Mp4Demuxer::treps() -> &[TrepRecord]` (downcast). A `trep` shorter
  than its 4-byte FullBox preamble or with a truncated `track_id` is
  rejected at parse time; a malformed `trep` reaching `parse_mvex` is
  dropped silently so a producer slip cannot brick `open()` (the box is
  informational). A child box whose declared size overruns the remaining
  `trep` body is clamped to the bytes available and ends the child walk;
  a trailing partial child header (fewer than 8 bytes) ends the walk
  cleanly. The 64-bit `largesize` child form (`size == 1`) is read via
  its 16-byte header. The version byte is tolerated even if non-zero,
  matching the `parse_leva` posture.
- Alternative startup sequence properties (ISO/IEC 14496-12 §8.8.16,
  `assp`): a `FullBox('assp', version, 0)` nested inside a `trep`
  (§8.8.15) that indicates the properties of the alternative startup
  sequence (`alst`, §10.3.2) sample groups in the subsequent track
  fragments of the `trep`'s track. §8.8.16.1 ties the box version to the
  `sbgp` version used for the `alst` grouping: version 0 (one implied
  entry — a signed `min_initial_alt_startup_offset`, no
  `grouping_type_parameter`) when the `alst` `sbgp` is v0; version 1 (a
  `num_entries`-long list of `(grouping_type_parameter,
  min_initial_alt_startup_offset)` pairs, one per alternative grouping)
  when it is v1. `min_initial_alt_startup_offset` is a lower bound on
  `sample_offset[1]` of the referred `alst` description entries: no value
  shall be smaller (§8.8.16.3). The demuxer decodes the `assp` child of
  any parsed `trep` into the typed `AsspRecord` (on `TrepChild::assp`)
  and appends the offset(s) to the flat `trep_<n>` metadata after the
  `assp` token (`assp(off=<i>)` for v0; `assp(<gtp>:<off> ...)` for v1).
  The structured record is also reachable via the public
  `oxideav_mp4::demux::parse_assp_box(&[u8])` entry point (typed
  `AsspRecord` / `AsspEntry`) for tooling holding the box body. The
  matching write side is `oxideav_mp4::demux::build_assp_box(&AsspRecord)`
  — the byte-exact inverse of `parse_assp_box`, emitting a complete
  `[size]['assp']` box for a muxer placing it inside a `trep`; it rejects
  records that would not round-trip (a v0 entry carrying a
  `grouping_type_parameter`, a v0 record without exactly one entry, or a
  version other than 0/1). Only versions 0 and 1 are defined; a truncated
  body, a v1 `num_entries` overrunning the body, or an unsupported
  version are rejected at parse time (a malformed `assp` then leaves
  `TrepChild::assp = None` while still contributing its type + length).
- Subsegment index (ISO/IEC 14496-12 §8.16.4, `ssix`): the top-level
  `FullBox(version = 0, flags = 0)` that maps levels (as assigned by
  the §8.8.13 `leva` box above) to byte ranges of the subsegments
  indexed by the immediately preceding `sidx` (§8.16.4.1 placement:
  zero or one per leaf-only `sidx`, as its next box;
  `subsegment_count` shall equal that sidx's `reference_count`), so a
  client can fetch a partial subsegment — e.g. only the lower temporal
  levels — by byte range. The §8.16.4.2 body (`subsegment_count` u32,
  then per subsegment a `range_count` u32 followed by packed
  `(level u8, range_size u24)` records that partition every byte of
  the subsegment, level-contiguous and in increasing level order for
  leaf subsegments) decodes into `SsixRecord` → `SsixSubsegment` →
  `SsixRange`. Every `ssix` met during the top-level walk is collected
  in file order and surfaced on `Demuxer::metadata()` as `ssix_<n>` =
  `"<subsegment_count> <total_range_count>"` (shape summary — the full
  table is reachable via the public
  `oxideav_mp4::demux::parse_ssix_box(&[u8])` entry point or the
  `Mp4Demuxer::ssixes()` accessor, downcast). Absent `ssix`, no keys
  are emitted; like `leva`, a malformed instance is dropped without
  failing `open()` (the box is informational — this demuxer seeks via
  `sidx` / `tfra` and never fetches partial subsegments). Only
  version 0 is defined and any other version byte is rejected rather
  than mis-read; both u32 counts are validated against the bytes
  actually present before any allocation. The §8.16.4.1 writer-side
  `range_count ≥ 2` minimum is **not** enforced on read. The matching
  `build_ssix_box(&SsixRecord)` builder emits a complete
  `[size]['ssix']` box for segment-index emitters pairing it with a
  `sidx`, rejecting `range_size` values above the 24-bit wire field's
  0xFF_FFFF ceiling instead of silently masking them.
- Ambient viewing environment (ISO/IEC 14496-12 post-2015 addition,
  `amve`): a track's `VisualSampleEntry` (`avc1` / `hvc1` / `av01` …)
  may carry an `AmbientViewingEnvironmentBox` — a plain `Box` (not a
  `FullBox`; no version/flags byte) with a fixed 8-byte body signalling
  the nominal ambient viewing environment for the display of the video.
  It is the file-format carriage of the same three syntax elements (with
  the same units and ranges) as the `ambient_viewing_environment` SEI
  message and the ISO/IEC 23091-3 (CICP) ambient-viewing-environment
  parameters: `ambient_illuminance` (0.0001 lux per unit),
  `ambient_light_x` / `ambient_light_y` (0.00002 CIE 1931 chromaticity
  per unit). The three raw integers are surfaced verbatim on
  `params.options` as `amve_ambient_illuminance`, `amve_ambient_light_x`,
  and `amve_ambient_light_y` (decimal) — a downstream HDR pipeline
  applies the unit scaling and can populate the matching SEI
  field-for-field with no conversion. The first `amve` met across a
  track's sample entries wins (one nominal environment per track); a
  body shorter than the fixed 8 bytes is dropped without aborting the
  open (the box is informational), and trailing bytes beyond byte 8
  (reserved for a future edition) are ignored. The structured record is
  reachable via the public `oxideav_mp4::demux::parse_amve_box(&[u8])`
  entry point (typed `AmveRecord` with `ambient_illuminance`,
  `ambient_light_x`, `ambient_light_y`) for tooling holding the box
  body. Absent `amve`, none of the keys are emitted. Distinct from and
  complementary to the mastering-display (`mdcv`) / content-light-level
  (`clli`) metadata, which describe the *content's* mastering
  environment rather than the *viewer's* ambient one.
- Stereo video (ISO/IEC 14496-12 §8.15.4.2, `stvi`): a video track that
  uses the restricted-scheme `stvi` SchemeType (stereoscopic video,
  §8.15.4.1) carries a `StereoVideoBox` inside its sample-entry
  `sinf/schi`, indicating that decoded frames hold either two spatially
  packed constituent frames forming a stereo pair (frame packing) or one
  of two views of a stereo pair (left / right in different tracks). The
  `FullBox(0, 0)` body is a packed `int(30) reserved` + `int(2)
  single_view_allowed`, then `int(32) stereo_scheme`, `int(32) length`,
  the `int(8)[length] stereo_indication_type` array, and optional
  trailing boxes. `single_view_allowed` signals which view(s) may be
  shown on a monoscopic single-view display (bit 0 = right view, bit 1 =
  left view); `stereo_scheme` selects the arrangement vocabulary (1 =
  the ISO/IEC 14496-10 frame-packing-arrangement SEI scheme, 2 = the
  ISO/IEC 13818-2 Annex L arrangement type, 3 = the ISO/IEC 23000-11
  scheme); `stereo_indication_type` is the scheme-specific arrangement
  code (preserved verbatim — its detailed meaning is owned by the named
  derived spec). The box is recovered from the `schi` of both encrypted
  (`enc*`) and non-encrypted (sample-entry-resident `sinf`) video
  entries; the first one encountered across a track's sample entries
  wins. Surfaced on `params.options` as `stvi_single_view_allowed` and
  `stvi_stereo_scheme` (decimal) plus `stvi_indication` (the raw
  `stereo_indication_type` bytes as lowercase hex, omitted when the
  indication is empty). The first 32-bit word's 30 reserved high bits
  are masked off so a producer slip on them does not corrupt
  `single_view_allowed`; a `length` that overruns the body is rejected
  rather than reading past the end, and trailing optional `any_box`
  bytes after the array are ignored. The structured record is reachable
  via the public `oxideav_mp4::demux::parse_stvi_box(&[u8])` entry point
  (typed `StviRecord` with `right_view_monoscopic_allowed()` /
  `left_view_monoscopic_allowed()` accessors) for tooling holding the
  box body. Absent `stvi`, none of the keys are emitted. The box version
  is tolerated even if non-zero (the layout is unambiguous), matching the
  `pdin` / `padb` posture. The matching write side is
  `oxideav_mp4::demux::build_stvi_box(&StviRecord)` — the byte-exact
  inverse of `parse_stvi_box`, emitting a complete `[size]['stvi']` box
  with the §8.15.4.2.2 `FullBox(0, 0)` body for a restricted-scheme
  (`stvi` SchemeType) muxer placing it inside a sample entry's
  `sinf/schi`.
- Bit rate (ISO/IEC 14496-12 §8.5.2, `btrt`): a `SampleEntry` (video /
  audio / metadata / text) may carry, optionally, a `BitRateBox` — a
  plain `Box` (no FullBox version/flags) with a fixed 12-byte body of
  three big-endian `u32`s: `bufferSizeDB` (size of the decoding buffer
  for the elementary stream, in bytes), `maxBitrate` (maximum rate in
  bits/second over any one-second window), and `avgBitrate` (average
  rate in bits/second over the whole presentation). It is the
  codec-agnostic carriage of the same three bandwidth quantities the
  MPEG-4 `esds` `DecoderConfigDescriptor` carries, usable by sample
  entries that have no `esds` (`avc1` / `hvc1` / `av01` video, `Opus` /
  `fLaC` audio, …). The three raw integers are surfaced verbatim on
  `params.options` as `btrt_buffer_size_db`, `btrt_max_bitrate`, and
  `btrt_avg_bitrate` (decimal) — an ABR packager validating a producer's
  declared rates, or a player sizing its receive buffer, reads them
  directly. The first `btrt` met on the active sample entry (`[0]`) wins
  (one per elementary stream); a body shorter than the fixed 12 bytes is
  dropped without aborting the open (the box is informational), and
  trailing bytes beyond byte 12 are ignored. The structured record is
  reachable via the public `oxideav_mp4::demux::parse_btrt_box(&[u8])`
  entry point (typed `BtrtRecord` with `buffer_size_db`, `max_bitrate`,
  `avg_bitrate`) for tooling holding the box body. Absent `btrt`, none
  of the keys are emitted.
- Picture geometry + colour (ISO/IEC 14496-12 §12.1.4–5, `pasp` / `clap`
  / `colr`): a `VisualSampleEntry` may carry a `PixelAspectRatioBox`
  (`pasp`, `hSpacing`/`vSpacing`), a `CleanApertureBox` (`clap`, the
  eight-u32 width/height/horiz-off/vert-off `N/D` fractions defining the
  active picture region), and one or more `ColourInformationBox`es
  (`colr`). For `colr` the three base-spec colour types are modelled:
  `nclx` (on-screen colours — `colour_primaries` / `transfer` /
  `matrix` 16-bit codes from ISO/IEC 23091-2 + `full_range_flag`),
  `rICC` / `prof` (restricted / unrestricted ICC profile, raw bytes
  preserved), and an `Other` fall-back keeping an unknown type +
  payload. Surfaced on `params.options` as `pasp_h_spacing` /
  `pasp_v_spacing`; `clap_width` / `clap_height` / `clap_horiz_off` /
  `clap_vert_off` (each `"<N>/<D>"`); and `colr_type` plus, for `nclx`,
  `colr_primaries` / `colr_transfer` / `colr_matrix` / `colr_full_range`
  (or `colr_icc_len` for an ICC profile). The first of each on the
  active entry wins (the spec lists `colr` boxes most-accurate-first).
  Public standalone parsers `demux::parse_pasp_box` / `parse_clap_box` /
  `parse_colr_box` decode each box body, and write counterparts
  `demux::build_pasp_box` / `build_clap_box` / `build_colr_box` emit
  each box byte-exact (the inverse of the parsers). A renderer reads the
  display aspect / crop rectangle and an HDR pipeline reads the colour
  signalling straight from the container. Absent the box, no keys are
  emitted.

### Muxer

Only codecs with an `mp4` sample-entry packaging are accepted. Codec
knowledge is confined to `sample_entries::sample_entry_for`; the rest
of the muxer appends opaque packet bytes.

Supported encode codec ids (produced sample entry FourCC in
parentheses):

- `pcm_s16le` → `sowt`
- `pcm_mulaw` / `pcm_alaw` → `ulaw` / `alaw` (plain 8-bit AudioSampleEntry)
- `flac` → `fLaC` with `dfLa` config (requires STREAMINFO extradata)
- `aac` → `mp4a` with `esds` (requires AudioSpecificConfig extradata)
- `mp3` → `mp4a` with `esds` `objectTypeIndication = 0x6B` (MPEG-1 audio;
  no DecoderSpecificInfo — the demuxer's OTI refinement resolves it back
  to `mp3`)
- `opus` → `Opus` with `dOps` (extradata is the RFC 7845 §5.1
  identification header, `OpusHead`…, as the demuxer reports it and as
  an Ogg source hands it over; it is rewritten into the box's layout —
  version 0, big-endian fields — on write and back on read. Extradata
  without the magic, or with the magic in front of a version-0 body, is
  written as the box body unchanged)
- `alac` → `alac` with `alac` magic-cookie config child (extradata is the
  cookie; the FullBox version/flags word is added on write / stripped on
  read)
- `ac3` → `ac-3` with `dac3` (extradata verbatim as the config-box body)
- `eac3` → `ec-3` with `dec3` (extradata verbatim)
- `h264` → `avc1` with `avcC` (requires AVCConfigurationRecord extradata)
- `h265` → `hvc1` with `hvcC` (requires HEVCDecoderConfigurationRecord)
- `av1` → `av01` with `av1C` (requires AV1CodecConfigurationRecord)
- `vp9` / `vp8` → `vp09` / `vp08` with `vpcC` (requires
  VPCodecConfigurationRecord, including its FullBox version/flags word —
  the demuxer's surfaced form)
- `h263` → `s263`, with a `d263` config child when extradata is present
  (opaque symmetric carriage; the demuxer surfaces the `d263` body)
- `mjpeg` → `jpeg`
- `mpeg4video` → `mp4v` with `esds` `objectTypeIndication = 0x20`
  (extradata, the headers down to the VOL, as DecoderSpecificInfo)
- `mpeg1video` / `mpeg2video` / `jpeg2000` → `mp4v` with `esds`
  `objectTypeIndication` 0x6A / 0x61 / 0x6E (ISO/IEC 14496-1 Table 5;
  no DecoderSpecificInfo)
- `mov_text` → `tx3g` (3GPP TS 26.245 timed text) — `text` handler + `nmhd`
- `webvtt` → `wvtt` (BMFF §12.6.3.2 XMLSubtitleSampleEntry sibling) — `subt` handler + `sthd`
- `ttml` → `stpp` (BMFF §12.6.3.2 XMLSubtitleSampleEntry) — `subt` + `sthd`
- `sbtt` → `sbtt` (BMFF §12.6.3.2 TextSubtitleSampleEntry) — `subt` + `sthd`
- `stxt` → `stxt` (BMFF §12.5.3.2 SimpleTextSampleEntry) — `subt` + `sthd`

For the subtitle codecs the muxer accepts the demuxer's surfaced
`extradata` verbatim (the post-preamble sample-entry payload: tx3g's
18-byte header, vttC config, stpp namespace strings, sbtt/stxt MIME
strings), so a demux → mux round-trip preserves the inner config.

Other codec ids fail with `Error::Unsupported` at `open`, never at
`write_packet` time. Demuxed but not written back: `prores` (the
sample entry type is the profile, which the stream parameters do not
state), `dts` (needs the `ddts` record), `vorbis`, and every
`mp4:<fourcc>` format.

#### Black-box matrix

Two tests run against `ffmpeg` / `ffprobe` (and `mpv` when present)
and skip without them; nothing they generate is committed.

`tests/blackbox_matrix.rs` (foreign → ours): **827 files, 827 agree**
(ffmpeg 9.0.1; 197 more combinations the tool declines to write). Every
codec the tool muxes into `mp4` / `mov` / `3gp` / `m4a` / `ismv`, every
`-movflags` layout and their combinations (fragmented by key frame /
duration / size / every frame, `empty_moov`, `default_base_moof`,
`separate_moof`, `omit_tfhd_offset`, `dash`, `cmaf`, `global_sidx`,
`negative_cts_offsets`, `frag_discont`, `delay_moov`, `isml`, hybrid),
rate × channel-count and size × pixel-format × GOP sweeps, start
offsets, VFR, one-sample and two-minute files, subtitles, chapters,
cover art, `cenc` protection. Compared per track with what the reader
reports: packet count, payload hash, pts / dts / duration, key-frame
and discard flags, codec id, time base, dimensions, rate, channels,
configuration record, start time. Where this crate reports something
else on purpose the test states the rule:

- signed composition offsets — CT = DT + offset (§8.6.1.3), where the
  reader moves the stream's pts or dts by a constant;
- QuickTime partial sync samples (`stps`) are not key frames;
- with a global `sidx` the `trun` sample flags, not the index, say
  which samples are sync samples;
- an attached picture is an `attached_pictures()` entry, not a stream;
  timecode, hint and chapter text tracks stay streams;
- big-endian PCM is delivered little-endian; FLAC extradata keeps the
  metadata block header; ALAC extradata is the cookie without its box.

`tests/blackbox_mux.rs` (ours → foreign, and foreign → ours →
foreign): 48 source clips (two of them demuxed only) × 10 writer modes
(progressive, faststart, `mov` and `ismv` brands, 64-bit `mdat`,
track-run chunks + `stz2`, four fragmented shapes) = **460 files, 0
differences**. The reader must
report for each rewritten file the packets and stream parameters of
the original, print nothing, decode it to the same output (sample-table
files; a fragmented one must decode cleanly), and its own copy of the
file must match its copy of the original; this crate must read its own
file back to the packets it was given; `mpv` must play it to the end.

Per codec the tool writes into these containers — (a) demuxed with the
right codec id and configuration, (b) written back:

| | (a) and (b) | (a) only | neither |
|---|---|---|---|
| video | H.264 (`avc1` / `avc3` in, `avc1` out), HEVC (`hvc1` / `hev1` in, `hvc1` out), AV1, VP9, MPEG-4 Part 2, MPEG-1 / MPEG-2 (`mp4v`), MJPEG, H.263, JPEG 2000 (`mp4v`) | ProRes, PNG (`png `), QuickTime Animation, SVQ1, DV | DNxHD, CineForm, FFV1, Dirac, v210, H.261, and MPEG-1 / -2 / JPEG 2000 under the tool's QuickTime types `m1v ` / `m2v1` / `mjp2` (all `mp4:<fourcc>`); PNG as `mp4v` (`mp4v:0x6d`) |
| audio | AAC LC / HE / HEv2, MP3, MP2 (as `mp3`), AC-3, E-AC-3, Opus, FLAC, ALAC, PCM s8 / s16 / s24 / s32 / f32 / f64 (either byte order in, little-endian out), G.711 A-law / µ-law | DTS, IMA ADPCM (`ima4`), PCM u8 | TrueHD (`mlpa`), iLBC |
| other | `mov_text` / `tx3g` | TTML (`stpp`), QuickTime `text`, timecode (`tmcd`), RTP hint tracks | — |

Never checked against an outside stream: VP8 (the tool does not write
it into these containers), `webvtt` / `sbtt` / `stxt` tracks, the
writer's `ttml` entry, `cbcs` / `cbc1` / `cens` protection (the tool writes `cenc`
only), this crate's own CENC writer, `stz2` and `co64` *input*, the
`meta` item boxes.

#### CENC protected-track muxing

`Mp4MuxerOptions::track_protection` (a list of `TrackProtection`
records, each keyed by `stream_index`) wraps the target track's sample
entry into its ISO/IEC 14496-12 §8.12 protected form: the FourCC
becomes `encv` / `enca` / `enct` / `encs` per the stream's media type
and a `sinf` box — `frma` (original format) + `schm` (`scheme_type`,
`scheme_version`) + `schi`/`tenc` (ISO/IEC 23001-7 §8.2 track
defaults) — is appended to the entry body, serialised through the
public `cenc::build_sinf_box`. The `(scheme_type, tenc)` pair is
validated at `open` through `CencSchemeDecision::new` (a §10 scheme
pins the `tenc` version; pattern schemes need a non-zero pattern pair)
plus `build_tenc_box`'s round-trip rules, so an envelope this crate's
own demuxer would reject cannot be emitted. `Mp4MuxerOptions::pssh`
emits moov-level `pssh` boxes (one per DRM system) after the `trak`
boxes — in fragmented mode, inside the init-segment `moov` after
`mvex`. On the plain (non-fragmented) muxer, protection is signalled only:
packet payloads are written as handed in, so the caller encrypts each
sample first (`cenc_cipher::encrypt_sample_in_place` with a decision
built from the same `(scheme_type, tenc)` pair) and carries per-sample
IVs / subsample maps through its own channel. On the fragmented muxer
the auxiliary information travels **in the file** — see the CENC
packaging subsection below. A demux of the produced file recovers the
original codec id via `frma` and surfaces `protection_scheme` /
`cenc_default_*` exactly as for foreign CENC files.

#### Self-describing CENC fragment packaging

`FragmentedMuxer::write_protected_packet(packet, SencSample)` queues
each protected sample's ISO/IEC 23001-7 §7.1 auxiliary information
(per-sample IV + optional subsample map) alongside the payload,
validated at queue time (§9.2 IV-supply discipline against the track
`tenc`, §9.5.1 subsample totals, §7.2.3 all-samples-or-none per
fragment). Each flush emits, per `traf`: a §7.2 `senc`
(`UseSubSampleEncryption` iff any sample maps subsamples), a §8.7.8
`saiz` (constant-size shortcut when sizes agree, `aux_info_type`
omitted per the §7.1 SHOULD), and a §8.7.9 `saio` whose single offset
is patched to the moof-relative position of the first `senc` entry
(§8.8.14 `default-base-is-moof`) — so every fragment is independently
decryptable (the §7.2.1 DASH Media Segment posture). Constant-IV
tracks without subsample maps omit all three boxes (§7.1 empty-aux
rule).

`write_protected_packet_grouped(packet, senc, Option<SeigEntry>)` adds
**key rotation**: per-sample §6 `seig` overrides are deduplicated (in
first-use order) into a fragment-local `sgpd('seig')` plus an
`sbgp('seig')` run-length map using the §8.9.4 fragment-local index
numbering (`0x10001`-based; 0 = `tenc` defaults). The write side is
`cenc::build_seig_entry`, the byte-exact inverse of `parse_seig`.

`cenc_packager::CencFragmentPackager` is the plaintext-in driver on
top: it owns the KID-keyed AES-128 content-key store, generates unique
per-sample IVs (a per-track 64-bit counter in IV bytes 0..8, so §9.3
CTR counter blocks never collide across samples under one key),
encrypts via `encrypt_sample_in_place` (`write_packet` for §9.4/§9.7
full-sample shapes, `write_packet_with_subsamples` for §9.5 NAL-video
shapes), and `rotate_key(kid, key, constant_iv?)` switches the active
key mid-stream through the `seig` channel (constant-IV schemes take a
fresh constant IV per key). `set_next_segment_pssh` scopes a licence
blob to the rotated fragment's `moof` (§8.1.1). The whole loop is
gated end-to-end: plaintext → packager → own demux
(`demux::open_typed` exposes the typed `Mp4Demuxer` with the
structured `senc_records` / `sai_records` / `traf_sample_groups`
accessors) → decrypt driven only by what the file says → byte-exact
plaintext, for every §10 scheme (`cenc` / `cbc1` / `cens` / `cbcs`,
full-sample + subsample + pattern + constant-IV shapes) and across
key-rotation boundaries.

#### Timing

Every packet comes back from a written file with the presentation
time, decode time and duration it went in with.

**Media timescale** (`mdhd`, ISO/IEC 14496-12 §8.4.2), per track, in
this order:

1. the caller's choice:
   `Mp4MuxerOptions::default().with_track_timescale(stream_index, 12288)`,
   or — for a muxer opened by name through the container registry,
   which takes no options — the stream option `mp4.timescale`
   (`stream.params.options.insert("mp4.timescale", "12288")`); the
   muxer option wins, and a stream option that is not a positive
   32-bit integer is refused at `open`;
2. an audio stream: its sample rate, so a tick is one audio frame;
3. the stream's own clock, the denominator of its reduced time base —
   `1/24` → 24, `1001/30000` → 30000, `1/1000` → 1000, `1/90000` →
   90000 — so every timestamp is a whole number of ticks;
4. a stream with no usable time base, or one finer than 10 MHz (where
   a 32-bit sample duration lasts minutes): the smallest power-of-two
   multiple of its frame rate's numerator that reaches 10000 — 24 →
   12288, 25 → 12800, 30000/1001 → 30000 — so frames of that rate are
   whole ticks;
5. 90000.

**Decode times.** A sample table stores a duration per sample and
every decode time is the sum of the durations before it (§8.6.1.2), so
the durations written are the steps between the packets' decode times,
not the packets' own `duration` fields — which need not add up to the
timestamps (a millisecond clock at 24000/1001 fps says 42, 42, 41, …;
variable durations under reordering are presentation-order steps;
subtitle cues leave gaps). The last sample of a track has no
successor: it gets its stated duration, else the duration of the
sample before it, else one frame period when the stream states a
frame rate, else one tick. A packet without timestamps continues from
the end of the one before it; timestamps that stand still fall back
to the stated durations.

**Rounding.** A timestamp that is not a whole number of ticks (only
possible under a caller-chosen timescale, rule 4 or 5, a packet
stamped in another time base than its stream, or audio stamped in
something other than its sample rate) is rounded to the nearest tick
on its own, and durations are differences of rounded times: the error
of any timestamp is at most half a tick however long the track, and
nothing is truncated. A composition offset (`ctts`, `trun`) is the
rounded presentation time minus the decode time the table gives the
sample.

**Limits.** `stts` / `trun` durations are 32 bits: a single sample
longer than 2³² ticks is refused with an error naming the option
above (at a microsecond clock that is 71 minutes). Track, media and
movie durations, edit-list fields and `tfdt` switch to their 64-bit
box versions when a value needs them.

**Edit lists and header durations.** Media time 0 is the first
sample's decode time, and an automatic edit list (`edts`/`elst`,
§8.6.5–6) puts the samples back where the packets said: an empty edit
(`media_time = -1`) when the first presented time is after 0, then one
edit from the media time of the first presented time — which skips
decode pre-roll at negative times (audio encoder priming, the decode
delay of a stream with B-frames) — to the end of the presented range.
Nothing is written when that mapping is the identity. Version 0
(32-bit) by default, version 1 for larger values. Controlled by
`Mp4MuxerOptions::write_edit_list` (default `true`). The lengths of
edits are movie-timescale ticks, so the movie timescale (`mvhd`) is
chosen to hold them exactly: the least common multiple of the media
timescales of the tracks that get an automatic edit list, taken up to
millisecond resolution (24 → 1008, 30000 with 48000 → 240000); the
first such audio track's sample rate when no 32-bit value is a common
multiple; 1000 when no track gets one. `tkhd` durations are the sum of
the track's edits, or without an edit list the media duration, to the
nearest movie tick (§8.3.2); `mvhd` is the longest track; `mdhd` is
the sum of the sample durations.

The fragmented muxer writes its init segment before the first packet:
it reserves 64 bytes (a `free` box) in each `trak` and, when a track's
first fragment is flushed, replaces them by the edit list — open-ended
(`segment_duration = 0`, §8.6.6.1) — if one is needed. Not knowing
which tracks will need one, its movie timescale is the common multiple
of all the media timescales (or the first audio track's sample rate,
or 1000 with automatic edit lists off). Each fragment's `tfdt` is the
decode time of its first sample: where a fragment went out before the
next packet of a track arrived, and that packet turns out later than
the last sample's stated duration said, the `tfdt` extends that sample
(§8.8.12.1). A trailing sample whose packet stated no duration is
not guessed at: it waits for the next fragment.

Measured by `tests/blackbox_timing.rs` (`ffmpeg` / `ffprobe` 9.0.1 and
`mpv` 0.41 as black-box tools): synthetic timelines laid over real
H.264 and AAC packets — 23.976, 24, 25, 29.97, 30, 48, 50, 59.94, 60
and 120 fps; packets stamped one tick a frame (`1/24`, `1001/30000`),
in `1/1000`, in `1/90000` and in `1/30000`-style clocks; constant and
variable frame durations; with and without decode-order reordering;
with and without stated durations; no audio, AAC at 44.1 kHz and at
48 kHz; a start delay; 1 frame to 1 minute (2 hours with
`OXIDEAV_MP4_TIMING_LONG=1`); progressive, faststart and fragmented
(by time and by key frame). For each file the black-box reader's
per-packet report (`-show_packets`: pts, dts, duration, compared as
exact rationals, never as rounded seconds) and its `r_frame_rate` /
`avg_frame_rate` for a constant rate must equal what went in; so must
this crate's own demuxer; and so must both again after a black-box
stream copy of the file (ours → black-box remux → black-box reader and
ours). All 1630 timelines are exact, and so are the 15 two-hour
ones of the long run (up to 864 000 video frames and 337 500 audio
packets a file, held to the black-box reader and this crate's
demuxer).

| | before | after |
|---|---|---|
| timelines read back exact by every reader | 986 of 1630 | 1630 of 1630 |
| black-box reader, file as written | 1036 | 1630 |
| this crate's demuxer, file as written | 986 | 1630 |
| constant rate reported as the frame rate | 1051 of 1150 | 1150 of 1150 |

What was wrong before, by size: decode times summed from stated
durations (every rounded clock, every variable-rate stream with
reordering), one-tick durations for packets that state none, start
delays truncated to milliseconds on the way in and again on the way
out. `tests/timing_exact.rs` runs 3200 such timelines through this
crate's demuxer without tools, and checks the header and edit-list
fields byte by byte.

Explicit per-track edit lists: `Mp4MuxerOptions::track_edit_lists` (a
list of `TrackEditList` records, each a `stream_index` plus
`demux::EditListEntry` entries) emits a caller-supplied `edts/elst`
verbatim, overriding the automatic start-delay form for that track —
and is written even when `write_edit_list` is `false` (the flag
governs only the automatic behaviour). Serialised through
`demux::build_elst_box`, so §8.6.6.3 round-trip violations (a
`media_rate_integer` outside {0, 1}, a final empty edit, a
`media_time` below the -1 sentinel, an empty entry list) and
out-of-range stream indices fail at `open`, never at `write_trailer`.
This is the write-side dual of `Mp4Demuxer::edit_list`: a remuxer
carries a source's elst across by feeding the demuxed slice straight
back in (mind the §8.6.6.3 unit split — `segment_duration` is in the
movie timescale; set `Mp4MuxerOptions::movie_timescale` to the
source's — left unset next to explicit edit lists it is the sample
rate of an audio track with an automatic edit list, in a fragmented
file of the first audio track, else 1000). The same option drives
the fragmented muxer's init segment: the list is written into the
init-`moov` trak, where the §8.6.6.1 zero-`segment_duration` form is
the idiomatic choice ("the edit provides the offset for the movie and
subsequent movie fragments") — e.g. a `media_time = 1024, duration =
0` entry cuts AAC priming ahead of the first presented CMAF sample
across every fragment.

Gapless audio timing: `Mp4Demuxer::gapless_timing(stream)` returns a
`demux::GaplessTiming` — encoder `priming` (the start skip), `valid`
(the exact length of the original signal) and `remainder` (the end
trim) in samples at the stream's reported `sample_rate`, the
`GaplessSource` they came from, and a `conflict` flag. Three carriages
are read and reconciled:

| Carriage | Read as | Exactness |
|---|---|---|
| One media edit (after any leading empty edits) on a track with a `roll` / `prol` sample group (§8.6.6, §10.1; QuickTime File Format appendix G) | `priming = media_time`, `valid = segment_duration`, remainder = rest of the track; source `elst` | one movie-timescale tick |
| `iTunSMPB` freeform item (first audio track) | priming / padding / original length fields; source `iTunSMPB` | sample-exact |
| The same single media edit with no roll group, when it trims anything | as above; source `elst-trim` | one movie-timescale tick |

Precedence when two are present: an item and an edit list that agree
(equal priming, valid lengths within one movie tick, or an open-ended
`segment_duration == 0` edit) yield the item's sample-exact numbers.
A *signalled* edit list that disagrees with the item wins — it is the
normative timeline and what the packet timestamps and `discard` flags
already reflect — unless it describes more samples than the track
holds while the item does not. A *plain* edit list that disagrees
loses to the item (without the roll group an edit list says nothing
about encoder delay). Either disagreement sets `conflict`. With no
carriage the result is `None` — the "assume 2112 for AAC" fallback is
reader policy and stays with the caller. An HE-AAC file that stores
the core rate in its `mp4a` entry keeps its counts in core-rate
frames; they are scaled by the SBR factor to match the reported
output rate. The track's decoded length is the sum of its sample
durations, a shortened final duration of an otherwise constant-frame
compressed track counting as a whole frame. The values are mirrored on the
stream's options as `gapless_priming` / `gapless_valid` /
`gapless_remainder` / `gapless_source` (plus `gapless_conflict = 1`),
and the roll group's `roll_distance` is available as
`Mp4Demuxer::audio_roll_distance(stream)` / the `audio_roll_distance`
option. A packet the edit list cuts into (it starts before the edit
but ends inside it) is delivered as presented, not `discard`: part of
its output is on the timeline and the cut inside it is the consumer's.

The muxers write the same carriages from
`Mp4MuxerOptions::track_gapless`, a list of
`TrackGapless::new(stream_index, priming, remainder)` directives:
an `elst` entry plus a `roll` group (`with_write_edit_list`, default
on; `with_roll_distance`, default `-1`) and the `iTunSMPB` item under
`moov/udta/meta/ilst` (`with_write_itunsmpb`, default on). The valid
length is the finished track's duration minus priming and remainder,
or `with_valid(Some(n))`. A fragmented output writes its `moov`
first: with the valid length stated both carriages are complete in
the init segment; without it the edit is written open-ended
(`segment_duration = 0`) with a zeroed item, and `write_trailer` seeks
back and fills both in, so a stream cut before its trailer still
carries the priming (a zeroed item reads as no item). `Mp4MuxerOptions::movie_timescale` sets the `mvhd` timescale; left
unset it is the sample rate of the first track with a gapless edit
list (so that edit list is sample-exact on its own), else the one the
automatic edit lists ask for (see Timing above), and 1000 otherwise. `BrandPreset::M4a` writes the `M4A ` major brand: a
black-box reader (run by `tests/gapless_mux.rs` when installed)
reports the written priming / valid / remainder for the edit list
alone, the item alone and both together, and consults the item only
under that brand. Directives that cannot be written faithfully
(non-audio stream, two per stream, an explicit `track_edit_lists`
entry for the same stream, an item for a stream other than the first
audio one, counts that overrun the track) are refused.
iTunes freeform `----` items (`mean` / `name` / `data`) reach
`metadata()` as `----:<mean>:<name>` with their trimmed string value.

Header timestamps (`mvhd` §8.2.2, `tkhd` §8.3.2, `mdhd` §8.4.2)
default to zero — the historical output and the "unset" reading.
`Mp4MuxerOptions::creation_time` stamps all three, in the ISOBMFF
epoch: seconds since 1904-01-01 UTC, not the Unix one
(`mp4_secs_from_unix_secs` / `mp4_secs_from_system_time` convert and
reject pre-1904 instants; `unix_secs_from_mp4_secs` goes back;
`MP4_EPOCH_OFFSET_SECS` is the raw constant). One value fills both
`creation_time` and `modification_time` of each box — the common case
of a file created and last modified at one instant — while
`Mp4MuxerOptions::modification_time` drives the two apart. Per-track
overrides go in `Mp4MuxerOptions::track_header_timestamps`, a list of
`TrackHeaderTimestamps` keyed by `stream_index` whose `track` is the
`tkhd` pair and `media` the `mdhd` one (§8.4.2 dates the media, §8.3.2
the track, and a producer may stamp them apart). An entry replaces the
pair it names rather than inheriting either half from the movie-wide
options; `media: None` reusing `track` is the only defaulting step.
`mvhd` keeps the movie-wide values, and an out-of-range index fails at
`open`. A timestamp past 2040-02-06 in either half — where the value
crosses `u32::MAX` — promotes that box from version 0 to version 1
with 64-bit time and duration fields, the same auto-promotion the
over-32-bit durations get. The plain, faststart and fragmented
(init-segment) paths all honour it.

The demuxer surfaces the same three pairs in the same units:
`Mp4Demuxer::mvhd_timestamps()`, `::tkhd_timestamps(stream)` and
`::mdhd_timestamps(stream)` (the latter two `None` for an unknown
stream) return a `demux::HeaderTimestamps`, with the version 0 and
version 1 layouts both widened to `u64` on intake. The same values
appear on the flat metadata channel as `mvhd_creation_time` /
`mvhd_modification_time` and the per-stream `tkhd_*` / `mdhd_*`
equivalents, each emitted only when non-zero — zero is the "unset"
encoding most files carry, and `HeaderTimestamps::is_unset` is the
typed form of that check. The two surfaces reach the same six fields,
so a remuxer carries a source's stamps across unchanged: same epoch,
same units, no conversion. The HEIF item properties `crtt` / `mdft`
are a separate surface — same 1904 origin, but microseconds, so these
helpers do not apply to them.

Sample groups (`sbgp` / `sgpd` / `csgp`, ISO/IEC 14496-12 §8.9.2 /
§8.9.3 / §8.9.5) are emitted per-track when supplied via
`Mp4MuxerOptions::track_sample_groups` (a list of `TrackSampleGroups`,
each keyed by `stream_index`). Inside each track's `stbl`, after the
chunk-offset table, the muxer writes all `sgpd` description boxes first
(so the tables an index box references are declared ahead of it), then
`sbgp` run-length maps, then `csgp` compact maps. `sbgp` and `csgp` are
*alternative* encodings of the same per-sample → group mapping — §8.9.5
permits at most one form per `grouping_type`, so a caller picks one
form per `grouping_type` and never both, while distinct `grouping_type`s
on the same track may each pick their own form. The `csgp` width codes
(index / count / pattern) are chosen automatically as the narrowest
§8.9.5 widths that hold every value and packed into `FullBox.flags`
alongside the `grouping_type_parameter_present` and
`index_msb_indicates_fragment_local_description` bits; the
pattern-vs-count 4-bit-agreement constraint is satisfied by promoting a
lone 4-bit code off code 0 if its partner is wider. Each emitted box
round-trips byte-exact back through the demuxer's `sbgp_<n>` /
`sgpd_<n>` / `csgp_<n>` metadata surface. The stateless byte builders
(`sample_groups::build_sbgp` / `build_sgpd` / `build_csgp`) are public
for callers assembling boxes outside the muxer.

Chunk offsets auto-promote from `stco` (32-bit) to `co64` (64-bit) when
any offset exceeds 4 GiB. The `mdat` box header is 32-bit by default
(byte-identical to the historical output for sub-4-GiB files); set
`Mp4MuxerOptions::large_mdat = true` to reserve the ISO/IEC 14496-12
§4.2 extended-size header (`[size=1]["mdat"][largesize:u64]`) so the
media payload may exceed 4 GiB. Because the direct-write path streams
`mdat` to the output before its final size is known, the header form is
chosen up front from this flag; the faststart path (which buffers the
payload) additionally promotes automatically when the compact 32-bit
`size` would overflow. Without the flag, a direct-write `mdat` that
grows past 4 GiB fails at `write_trailer` with a message pointing at
`large_mdat`.

#### Fragmented / DASH / CMAF segment writing

The `dash`, `cmaf`, and `ismv` registry entries select the fragmented
muxer (`oxideav_mp4::frag::open_fragmented_typed`). It emits an init
segment (`ftyp` + `moov` with `mvex`/`trex` per track) followed by one
`styp? + sidx? + moof + mdat` segment per fragment cadence boundary, and
a trailing `mfra`/`tfra`/`mfro` random-access index. The per-segment
`styp` (ISO/IEC 14496-12 §8.16.2 Segment Type Box) is controlled by
`FragmentedOptions::styp`.

For caller-driven per-segment control, the
`FragmentedMuxer::write_fragmented_segment_with_styp(major_brand,
compat_brands)` inherent method marks the *next* emitted segment's
`styp` to use the given DASH/CMAF `(major, compat)` pair, overriding the
preset for one segment (then consumed). The stateless byte builder is
also exposed via the public `oxideav_mp4::styp` module —
`build_styp(major, compat)` / `write_styp(writer, major, compat)` —
mirroring the read-side `parse_styp` in oxideav-mov so a producer
round-tripping a parsed `Styp` can emit the same byte sequence.

A caller that owns the segment boundary (a live fMP4 sink pushing
segments on its own clock, for instance) forces one with
`FragmentedMuxer::flush_fragment()`: every pending sample — a trailing
keyframe included, unlike the automatic `EveryKeyframe` cadence, which
holds the just-pushed keyframe back to open the next fragment — is
written as one `styp? + moof + mdat` segment, and a call with nothing
pending is a no-op. The configured cadence keeps firing between
explicit calls; `write_trailer` flushes whatever remains.

One or more `pssh` (ProtectionSystemSpecificHeaderBox, ISO/IEC 23001-7
§8.1) boxes can be attached to the *next* fragment's `moof` via
`FragmentedMuxer::set_next_segment_pssh(iter)`. Per §8.1.1 a `pssh` may
live in the `moov` **or** a `moof`; a box queued here is written after
that fragment's `mfhd` and before its `traf` boxes, scoping its DRM
header to the fragment's samples only (per-fragment key rotation). The
request is consumed per fragment; the demuxer surfaces the box on
`Demuxer::metadata()` as `moof_pssh_<n>` keyed by the fragment's
`mfhd.sequence_number`. This complements the init-segment-level
`Mp4MuxerOptions::pssh` boxes.

A `prft` (ProducerReferenceTimeBox, ISO/IEC 14496-12 §8.16.5) can be
attached to the *next* fragment via
`FragmentedMuxer::set_next_segment_prft(reference_track_id,
ntp_timestamp, media_time, flags)` (or `..._prft_v1(..)` to force the
64-bit-`media_time` version-1 layout). The box is written immediately
before that fragment's `moof`, after any `sidx`/`styp` — the position
§8.16.5 requires since `prft` relates to the next `moof` in bitstream
order — and its size is folded into the enclosing `sidx`
`referenced_size` so a byte-range fetch still reaches the `moof`. The
request is consumed per fragment (one `prft` per `moof`). `ntp_timestamp`
is NTP 64-bit 32.32 fixed-point (high 32 bits = seconds since 1900-01-01,
low 32 bits = fractional seconds); `media_time` is the same instant on
the reference track's media clock (decode time). The box version is
auto-selected (v0 `u32` `media_time` when it fits, else v1 `u64`). This
is the write-side dual of the read-side `parse_prft_box` / `PrftRecord`.

A `leva` (LevelAssignmentBox, ISO/IEC 14496-12 §8.8.13) is emitted inside
the init-segment `mvex` (after the `trex` boxes) when
`FragmentedOptions::levels` is non-empty — one `LevaEntry` per declared
level, serialised through `demux::build_leva_box`. The level *order* in
that slice is the level *number* a sibling `ssix` refers to. The default
(empty) `levels` writes no `leva` and keeps the init segment
byte-identical to before. This is the write-side dual of the read-side
`parse_leva_box` / `LevaRecord`.

A `trep` (TrackExtensionPropertiesBox, ISO/IEC 14496-12 §8.8.15) is
emitted inside the init-segment `mvex` (after the `trex` boxes and after
any `leva`) for each record in `FragmentedOptions::treps` — one box per
record, in slice order, serialised through `demux::build_trep_box`. Each
record documents characteristics of one track in the subsequent
fragments; the one base-spec-defined child, `assp` (Alternative Startup
Sequence Properties Box, §8.8.16), is serialised from its typed
`AsspRecord` when present on a `TrepChild`. The default (empty) `treps`
writes no `trep` and keeps the init segment byte-identical to before.
This is the write-side dual of the read-side `parse_trep_box` /
`TrepRecord` (and `parse_assp_box` / `AsspRecord`).

Empty time (ISO/IEC 14496-12 §8.8.6.1 "empty inserts" — e.g. audio
silence suppression) is written via
`FragmentedMuxer::insert_empty_time(stream_index, duration)`: pending
samples are flushed, then one standalone gap fragment
`moof(mfhd + traf(tfhd + tfdt))` is emitted whose `tfhd` carries the
§8.8.7.1 `duration-is-empty` flag naming the interval (in the track's
media timescale) — per §8.8.8.1 the traf has no `trun` and no `mdat`
follows. The track's running decode time advances by the gap, so
subsequent fragments' `tfdt` (and the next `sidx`'s earliest
presentation time) land after it — packets whose own timestamps
already skip the gap stay where they say, packets that carry on as if
nothing was inserted are moved past it. The gap fragment consumes a
`mfhd.sequence_number` but gets no `styp` / `sidx` / `tfra` entry (a
timeline artefact, not an addressable segment). Per §8.8.7.1
("It is an error to make a presentation that has both edit lists in
the Movie Box, and empty-duration fragments") the call is rejected
when the muxer was opened with explicit `track_edit_lists`. This is
the write-side dual of the demuxer's `frag_empty_duration_<n>` /
`empty_duration_records()` surface, and a mux → demux round-trip
recovers the gap position and length exactly.

A `mehd` (MovieExtendsHeaderBox, ISO/IEC 14496-12 §8.8.2) is written as
the first child of the init-segment `mvex` when
`FragmentedOptions::write_mehd` is set: a version-1 (64-bit) box is
reserved with `fragment_duration = 0` at `write_header` and the eight
duration bytes are patched in place at `write_trailer` with the sealed
§8.8.2.3 total — "the duration of the longest track, including movie
fragments", each track's cumulative decode time rescaled media → movie
timescale with ceiling division. A sealed file then demuxes with an
authoritative `Demuxer::duration_micros` even though `mvhd.duration`
is 0, and the raw value surfaces as the `mehd_fragment_duration`
metadata key (the read side documented above). If the trailer is never
reached (truncated live capture) the placeholder 0 is the §8.8.2.1
"compute by examining each fragment" posture readers already handle.
Default `false` — no `mehd`, init segment byte-identical to before
(the right choice for live output where the init segment ships before
the stream ends).

An `ssix` (SubsegmentIndexBox, ISO/IEC 14496-12 §8.16.4) is emitted
immediately after each per-fragment `sidx` when `FragmentedOptions::
emit_ssix` is set (and `emit_random_access_indexes` is on, since the
`ssix` documents that `sidx`). Each emitted `ssix` carries
`subsegment_count == 1` — matching the one-reference `sidx` — and
partitions the fragment's single subsegment (`styp? + prft? + moof +
mdat`) into two level byte ranges that together cover every byte: the
leading `styp? + prft? + moof` metadata range and the trailing `mdat`
media range. The two level numbers are `FragmentedOptions::ssix_levels`
(default `(1, 2)`). The §8.16.4 `range_count ≥ 2` minimum and the
"ranges partition the subsegment" requirement hold by construction; a
range exceeding the 24-bit `range_size` field is rejected rather than
truncated. This is the write-side dual of the read-side `parse_ssix_box`
/ `SsixRecord`, completing `leva`/`ssix` partial-subsegment-fetch
read+write symmetry.

#### Sample-group muxing

Sample groups (`sbgp` / `sgpd`, ISO/IEC 14496-12 §8.9.2 / §8.9.3) are
emitted per track via `Mp4MuxerOptions::track_sample_groups`. Each
entry's `sbgp` and `sgpd` Vecs are placed at the end of the target
track's `stbl` body after the chunk-offset table; `sgpd` is written
before `sbgp` so the description table the per-sample index references
is declared first (§8.5.1 ordering). The
`oxideav_mp4::sample_groups::{SampleToGroup, SampleGroupDescription,
build_sbgp, build_sgpd}` API also stands alone for callers that want
to assemble the raw boxes themselves.

The version pick for `sgpd` is automatic per §8.9.3.2: a `Some(_)`
`default_sample_description_index` with shared-length entries → v2
(no per-entry length); shared-length entries alone → v1 with fixed
`default_length`; mixed-length entries → v1 with per-entry
`description_length`. The deprecated version-0 "no length signalling"
form is not emitted. The grouping-type-specific entry payload itself
is opaque to the container — callers supply already-serialised
`Vec<u8>` per entry.

`sbgp` chooses v0 (no `grouping_type_parameter`) or v1 (`Some(_)`) per
§8.9.2; a `group_description_index` ≥ `0x10001` (movie-fragment-local
per §8.9.4) is written verbatim, the muxer does not resolve it.

The compact form `csgp` (CompactSampleToGroupBox, ISO/IEC
14496-12:2020 §8.9.5) has a matching builder
`oxideav_mp4::sample_groups::build_csgp(&CompactSampleToGroup)`,
the byte-exact inverse of the demuxer's `parse_csgp` (round-tripped in
tests through the public `oxideav_mp4::demux::parse_csgp_box` entry
point). `CompactSampleToGroup` carries a `grouping_type`, an optional
`grouping_type_parameter`, and a list of `CompactSampleToGroupPattern`
(each a `sample_count` plus a per-pattern `indices` run). The three
bit-field width codes (`index_size_code` / `count_size_code` /
`pattern_size_code`) are chosen automatically as the narrowest §8.9.5
widths — `width = 4 << code`, i.e. 4/8/16/32 bits — that hold every
value present, and packed into the overloaded `FullBox.flags` field
together with the `grouping_type_parameter_present` bit. From
`pattern_count` onward the `(pattern_length, sample_count)` array and
the flattened index run are bit-packed MSB-first with no byte alignment
between fields (the trailing partial byte is zero-padded). A
`sample_group_description_index` ≥ `0x8000_0000` (the fragment-local
high bit, §8.9.4) is written verbatim; the builder does not synthesise
it.

### Seek strategy

`seek_to(stream, pts)` positions the demuxer so that decoding from the
next packet gives correct output at `pts`, and returns the
presentation time of the packet it landed on:

- `pts` is on the **presentation timeline**: the composition time
  (ISO/IEC 14496-12 §8.6.1.3, decode time plus `ctts` / `trun`
  offset) after the edit list (§8.6.6) — the same timeline packet
  `pts` values are on. A start-delay empty edit, a trimming edit and
  B-frame reordering are therefore already accounted for.
- The landing packet is the stream's **last sync sample whose
  presentation time is at or before `pts`**, or the first sync sample
  when `pts` precedes them all. Under a trimming edit list, target 0
  lands on the sync sample the first presented picture depends on,
  which sits before the edit and carries a negative timestamp.
- For an **audio stream with a `roll` / `prol` sample group** (§10.1)
  the landing point is moved back by the roll distance (one packet for
  AAC's `-1`), then — for `prol`, where not every sample is a sync
  sample — to the sync sample at or before it, so the decoder has its
  pre-roll before the target.
- The lookup is the same for sample-table files and fragmented ones,
  with or without `sidx` / `mfra`: those indexes let a reader locate a
  fragment it has not read, and this demuxer has every fragment's
  samples in hand (they remain available through `sidxes()` /
  `tfras()` / `ssixes()` for byte-range planning). Their times are
  also media times, not presentation times, so answering from the
  samples is what keeps a seek exact under an edit list.

The lookup is a binary search over a per-stream index of sync samples
(presentation time → position), built on the stream's first seek: 16
bytes per sync sample of the streams actually seeked, nothing for a
demuxer that never seeks. `tests/seek_exact.rs` checks every target
time across small self-muxed files against a scan of the packet list,
for the progressive, faststart and fragmented layouts (indexed and
not, fragments that start off a sync sample), with composition
offsets, start delays, trimming edit lists and audio roll distances.

### Throughput

`benches/throughput.rs` (`cargo bench --bench throughput`, no harness)
muxes 2 000 001 interleaved packets (one video frame, two audio
packets, repeated; 24–63 and 16 byte payloads) into a progressive file
and 300 000 into a fragmented one (4000 one-second fragments), then
times each stage. Medians of 3–5 runs on a shared, loaded machine
(an arm64 desktop; expect ±30 % between runs):

| Stage | Before | After |
|---|---|---|
| `open`, progressive, 2 M samples | 140 ms | 25–49 ms (9 ms since tables are read on demand) |
| `seek_to`, progressive, per seek | 902 µs | 1.1 µs (3 µs since tables are read on demand) |
| `seek_to`, fragmented, per seek | 155 µs | 0.17 µs |
| open + read every packet, `std::fs::File`, progressive | 2996 ms | 111–141 ms |
| open + read every packet, `std::fs::File`, fragmented | 466 ms | 45–66 ms |
| `next_packet`, in memory | 43–48 ms (≈ 45 M packets/s) | unchanged |
| `moov` size, 2 M samples, default options | 15.36 MiB | 10.28 MiB |
| `moov` size, `TrackRuns` + `compact_sample_sizes` | — | 5.82 MiB |
| `write_trailer`, progressive | 14–16 ms | 14–16 ms (7 ms compact) |
| `write_packet` | ≈ 30 M packets/s progressive, ≈ 11 M fragmented | 35 M progressive, 14 M fragmented (exact-timing clock with a 64-bit fast path; same run, same load: 29 M and 11 M before) |

Stage breakdown of the 140 ms `open` before the pass: expanding the
sample tables 97 ms, parsing `moov` 24 ms, sorting into file order
15 ms, the rest 4 ms. Expansion built four per-sample side tables and
a hash set of sync samples and re-summed each chunk's sizes per
sample (quadratic in samples per chunk); it is now a pull walk of run
cursors per track, and the tracks are merged into file order as they
are walked, which removes the sort (a track whose own offsets go
backwards falls back to sorting). Parsing copied each box body once
per nesting level (six copies of a sample table); bodies are now
borrowed. Two smaller per-sample passes run only for the files that
need them (fragments; a gapless carriage). Reading through a
file was two system calls per packet; `next_packet` now fills a
64 KiB read-ahead block (`Mp4Demuxer::set_read_block_size`, `0` =
off, which also frees the block: the trade is 64 KiB per demuxer).
Seeking scanned every sample; it is a binary search over a lazily
built index (16 bytes per sync sample of the streams seeked).

On the write side the sync-sample table of an all-sync track is no
longer written (§8.6.2.1: absent means every sample is a sync sample)
— a third of the `moov` above. Two opt-in table shapes shrink it
further: `ChunkPolicy::TrackRuns` (a chunk is a whole run of one
track's consecutive samples, capped at 1024, so `stco` / `stsc`
describe the interleave and nothing finer) and
`Mp4MuxerOptions::compact_sample_sizes` (`stz2`, §8.7.3.3: 4, 8 or 16
bits a sample when the sizes fit). Both are off by default: one chunk
per video sample and `stsz` are the shapes every reader handles.

A movie whose samples all sit in its sample tables (no movie
fragments) is read from those tables as packets are asked for: `open`
keeps the tables as the file states them — run-length where the file
is (4 bytes a sample of varying size, 8 or 12 a run of durations,
offsets or chunks) — and a cursor per track, and the tracks are merged
into file order a packet at a time. A seek places every cursor by
table arithmetic (time-to-sample runs → sample, sample-to-chunk runs →
chunk, chunk offset plus the sizes before it in the chunk), with a
per-stream list of sync samples built on the stream's first seek. The
packets, their order, and where a seek lands are those of the expanded
tables: `tests/on_demand.rs`, the three black-box matrices and the
`demux` fuzz target open every file both ways and compare. Two kinds
of file are still expanded into a 56-byte record per packet at `open`:
one with movie fragments (every `moof` is parsed up front, which is
what its accessors and seeking rest on), and one whose tables are
irregular (chunk offsets that go backwards or overlap, sample-to-chunk
runs out of order or short of the sample count, an unsorted sync
table).

Large files from a black-box muxer, this round (`examples/mp4time.rs`
under `/usr/bin/time -l`, medians of three runs, files in the page
cache, on a shared machine under heavy load — compare within a row):

| File | | Before | After |
|---|---|---|---|
| 2 h Opus in 2.5 ms packets, 41 MiB (2.88 M samples, chunks of 95 580) | `open` | 39.8 ms | 5.3 ms |
| | peak resident set | 246 MiB | 26 MiB |
| | read every packet | 53 ms | 71 ms |
| | `seek_to` | 7.5 µs | 0.4 µs |
| 2 h 60 fps H.264 with B-frames + AAC, 48 MiB (769 501 samples), progressive | `open` | 20.7 ms | 7.8 ms |
| | peak resident set | 66 MiB | 29 MiB |
| | read every packet | 22.9 ms | 32.6 ms |
| | `seek_to` | 0.34 µs | 4.4 µs |
| the same, moov first | `open` / peak | 18.1 ms / 66 MiB | 5.7 ms / 29 MiB |
| the same, fragmented at every key frame (7200 fragments) | `open`, from a file | 37–40 ms | 24.5 ms |
| | `open`, from memory | 22 ms | 22 ms |
| | peak resident set | 53 MiB | 53 MiB |
| 1 h PCM s24 stereo 48 kHz `.mov`, 989 MiB (172.8 M table samples) | `open` / peak | 2.5 ms / 15 MiB | 1.5 ms / 8 MiB |
| | `seek_to` | 0.45 µs | 2.1 µs |

Reading every packet now includes walking the tables (the work `open`
used to do), so it is slower by about what `open` gained on a file
read to the end; open-then-read-all is 93 → 76 ms on the Opus file and
level on the video one. A seek on a stream with a sync table places
every track through half a dozen binary searches instead of indexing
one array: microseconds either way. The fragmented file's gain is the
top-level box walk, which went through the input one header, one body
and one skip at a time — five system calls a fragment — and now reads
a window sized by the last `moof`: one seek and one read a fragment.
Its 22 ms in memory is the fragments themselves (12 ms parsing 14 400
track runs into 769 501 records) and is unchanged.

The pass before that one, which stopped expanding constant-size
tables of uncompressed audio and shrank the per-sample record (same
method; "After" here is the "Before" of the table above, measured on a
quieter machine):

| File | Stage | Before | After |
|---|---|---|---|
| 10 min PCM s16 stereo 48 kHz, `.mov`, 110 MiB (28.8 M table samples) | `open` | 354 ms | 0.47 ms |
| | read every packet | 427 ms (28.8 M packets) | 10.3 ms (28 125 packets, 10.6 GiB/s) |
| | `seek_to` | 85 µs | 0.07 µs |
| | peak resident set | 2751 MiB | 5 MiB |
| 60 min PCM s24 stereo 48 kHz, `.mov`, 989 MiB (172.8 M table samples) | `open` / read / peak | not run (≈ 16 GiB of records) | 2.8 ms / 134 ms / 18 MiB |
| 2 h Opus in 2.5 ms packets, 38.5 MiB (2.88 M samples) | `open` | 33.7 ms | 33.6 ms |
| | read every packet | 37.6 ms | 36.5 ms (79 M packets/s) |
| | peak resident set (with the seek index) | 290 MiB | 246 MiB |
| 20 min 720p H.264 + AAC, 585 MiB, progressive | `open` / read | 2.0 ms / 58 ms | 2.1 ms / 57 ms (10 GiB/s) |
| the same, fragmented at every key frame | `open` / read | 4.6 ms / 54 ms | 4.6 ms / 55 ms |

The per-sample record went from 72 to 56 bytes (presentation times are
derived from the media decode time, the composition offset and the
edit's shift instead of being stored twice).

Bounds on hostile input (audited by reading, and fuzzed): every box
body is read with the declared size as a limit, never as an
allocation; table reservations are capped by the bytes that back the
table; a constant-size `stsz` may not describe more bytes than the
file has, and all tracks together may not describe more than two
samples per byte of file; fragment runs draw on a whole-file sample
budget; a 64-bit `largesize` and a size-zero trailing box (to end of
file) are accepted at the top level; the one recursive walker
(`wave` atoms) is depth-limited; run-length tables are walked by
cursors bounded by the sample count, whatever counts they claim.

### Not (yet) supported

- In-pipeline CENC decryption — the AES-128 CTR / CBC driver
  exists (`cenc_cipher::decrypt_sample_in_place`, all four §10
  schemes), but the demuxer does not invoke it automatically:
  `read_packet` still yields ciphertext payloads and the caller —
  the party holding the content key for the sample's KID — calls
  the driver per sample. Key acquisition (DRM license exchange
  against the `pssh.SystemID` blob) is out of scope by design.
  (The `senc`-less aux-info carriage is no longer a gap:
  `Mp4Demuxer::resolve_sai_aux_info` fetches and bridges it — see
  the `saiz`/`saio` bullet above.)
- Automatic mid-stream codec re-dispatch on a sample-description
  switch. All `stsd` entries are parsed and surfaced (§8.5.2), and the
  per-packet `sample_description_index` is now resolved from the
  covering `stsc` entry (§8.7.4) / the fragment's `tfhd`-or-`trex`
  value (§8.8.7) and surfaced via
  `Mp4Demuxer::sample_description_index_of_last_packet` — so a caller
  *detects* the switch (index ≥ 2 = this packet was authored against
  the `stsd_<n>` entry, not the active `[0]`) and re-opens its decoder
  against that entry's config. What remains out of scope is doing that
  re-dispatch automatically inside `next_packet`.

## Container registry

```rust
let mut ctx = oxideav_core::RuntimeContext::new();
oxideav_mp4::register(&mut ctx);
// or, with a bare container registry:
let mut reg = oxideav_core::ContainerRegistry::new();
oxideav_mp4::register_containers(&mut reg);
```

Registers:

- Demuxer `"mp4"` (also serving `.mp4`, `.m4a`, `.m4v`, `.3gp`, `.mov`,
  `.ismv`).
- Muxers `"mp4"`, `"mov"`, `"ismv"`, and the fragmented `"dash"` /
  `"cmaf"` (`.m4s`).
- A content probe that recognises `ftyp` / `wide`+`ftyp` / `moov`.

## Fuzzing

Six `cargo-fuzz` targets exercise the BMFF surface, sharing an
`oxideav_mp4_fuzz` library (a `Recipe` byte-reader, a
valid-by-construction `MuxPlan`, and a full-accessor demux battery):

```sh
cd fuzz
cargo +nightly fuzz run demux            # arbitrary bytes → open-or-error
cargo +nightly fuzz run box_parsers      # every standalone box parser
cargo +nightly fuzz run mux_roundtrip    # mux → demux byte-exact identity
cargo +nightly fuzz run structured_mutate # corrupt writer-shaped fixtures
cargo +nightly fuzz run meta_graph       # HEIF item graphs
cargo +nightly fuzz run cenc_roundtrip   # encrypt∘decrypt identity
```

- **`demux`** — arbitrary bytes through `open_typed`, then the whole
  public accessor set (CENC / PIFF / `emsg` / HEIF item resolution /
  edit lists / fragment records / `resolve_sai_aux_info` so the
  attacker-controlled `saiz`/`saio` seek + §7.1 cell-parse path is
  covered), gapless reconciliation and roll distances, a 256-packet
  drain through a read-ahead block of input-chosen size, and seeks on
  every stream at the extremes and at input-derived times. Asserts
  open-or-error, never a panic / abort / OOM.
- **`box_parsers`** — hostile bytes through every standalone public
  box parser, asserting a **parse∘build fixed-point** wherever the
  byte-exact builder dual exists (parser and builder must agree on the
  wire format, not merely not-crash).
- **`mux_roundtrip`** — valid-by-construction recipes must mux and
  re-demux byte-exactly (payloads + pts) across plain / faststart /
  fragmented (incl. `styp` + `sidx`/`mfra`) layouts, with pts identity
  held exact through the media↔movie timescale rescale and a
  start-delay `elst`; recipes also switch on track-run chunks, `stz2`
  sizes and a gapless metadata item, which must read back as written.
- **`structured_mutate`** — writer-shaped fixtures with fuzz-directed
  byte flips, truncations, and targeted overwrites right after the
  sample-table / fragment / index FourCCs the offset walkers
  arithmetic on.
- **`meta_graph`** — builder-assembled `iloc`/`iinf`/`iref`/`ipma`
  catalogues (every construction method, reference cycles, out-of-range
  property indexes) reparse identically, then survive hostile mutation
  of the `meta` body.
- **`cenc_roundtrip`** — encrypt∘decrypt identity under
  arbitrary-but-valid §10 scheme × `tenc` × subsample-partition
  metadata, plus hostile `plan_sample_cipher` / `senc` / `seig` walks.

Each target asserts nothing panics, aborts, or OOMs (round-trip
targets additionally assert their identity contract). Seed corpus +
regression artefacts live under `fuzz/corpus/<target>/`. The fuzz
crate has its own `[workspace]` and a committed `Cargo.lock` for
reproducibility; a daily `Fuzz` workflow runs the whole battery. The
corpus includes muxer-produced fragmented seeds — a sealed-`mehd` file
with an empty-time gap fragment, a senc-stripped CENC file carrying
the `saiz`/`saio` aux-info form, and gapless audio files (edit list +
`roll` group + metadata item; a fragmented one filled in at the
trailer; one whose carriages contradict each other).

Pinned regressions worth calling out:

* **`tcmi` / `text` Pascal-string round-trip** (§12) — a `font_name`
  longer than the 255-byte Pascal ceiling (the lossy U+FFFD expansion
  of non-UTF-8 wire bytes triples the byte length) was truncated at a
  raw byte index, slicing a multi-byte char and growing a
  replacement-character tail on reparse. The builders now truncate on
  a char boundary. Pinned as `regression_tcmi_overlong_lossy_name.bin`.
* **`fd` / `hint` child-walker overflow** (§4.2) — a hostile
  `largesize` near `u64::MAX` (or an oversize `size32`) overflowed the
  `pos + total` bound check before it could reject the child. Both
  walkers now bound with `checked_add`. Pinned as
  `regression_fd_largesize_overflow.bin`.
* **Extended-size u64 overflow** — a `size=1 largesize=u64::MAX`
  extended box anchored at a non-zero file offset used to overflow
  every downstream `body_start + payload_size` arithmetic site
  (the §8.16.3 `sidx` end-anchor computation is the most exposed
  example). `read_box_header` now `checked_add`s `start + total_size`
  and rejects the header before any caller computes a derived end
  byte. Replayed by `tests/largesize_overflow.rs` and two boundary
  unit tests in `src/boxes.rs`.

* **Extended-size u64 overflow** — a `size=1 largesize=u64::MAX`
  extended box anchored at a non-zero file offset used to overflow
  every downstream `body_start + payload_size` arithmetic site
  (the §8.16.3 `sidx` end-anchor computation is the most exposed
  example). `read_box_header` now `checked_add`s `start + total_size`
  and rejects the header before any caller computes a derived end
  byte. Replayed by `tests/largesize_overflow.rs` and two boundary
  unit tests in `src/boxes.rs`.
* **Unbacked-count allocations** (five shapes, one campaign) — a
  forged 32-bit count in a structure whose entries consume little or
  no wire data used to drive multi-GiB allocations from sub-KiB
  inputs: a defaults-only `trun` (zero bytes per declared sample), a
  constant-size `stsz` (`sample_count × sample_size` beyond the file
  size), a `next_packet` payload buffer for a sample size the input
  cannot hold, a `tfra` entry-table reserve ahead of its validation,
  and a zero-width-entry `senc` (IV size 0, no subsample flag). Every
  materializing count is now backed: fragmented sample counts are
  charged against a whole-file sample budget (no file can hold more
  samples than it has bytes), constant-size `stsz` validates against
  the file size, packet reads validate `offset + size` against the
  input length, and the moov table parsers clamp their reservations
  to what the box body can back. Each shape is pinned as a
  `regression_*` corpus entry, with matching unit / integration
  tests.

## License

MIT — see [LICENSE](LICENSE).
