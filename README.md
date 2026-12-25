# oxideav-mp4

[![CI](https://github.com/OxideAV/oxideav-mp4/actions/workflows/ci.yml/badge.svg)](https://github.com/OxideAV/oxideav-mp4/actions/workflows/ci.yml) [![crates.io](https://img.shields.io/crates/v/oxideav-mp4.svg)](https://crates.io/crates/oxideav-mp4) [![docs.rs](https://docs.rs/oxideav-mp4/badge.svg)](https://docs.rs/oxideav-mp4) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Pure-Rust **MP4 / ISO Base Media File Format** container — demuxer
(probe + sample-table expansion + seek, and a forward-only reader for
movie fragments as they arrive) and muxer (moov-at-end by
default, optional faststart rewrite). Three brand presets share one
implementation: `mp4`, `mov` (QuickTime), and `ismv` (Smooth Streaming
ftyp, non-fragmented layout). Zero C dependencies.

Part of the [oxideav](https://github.com/OxideAV/oxideav-workspace)
framework but usable standalone.

[Engineering notes](ENGINEERING.md) cover sample tables, fragmentation, seeking, throughput and fuzzing.

## Installation

```toml
[dependencies]
oxideav-core = "0.1"
oxideav-mp4 = "0.0.11"
```

## Quick use

### Demux an MP4 and feed packets into a codec

```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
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
    Ok(())
}
```

### Read movie fragments as they arrive (HLS / DASH / CMAF, a download in progress)

`FragmentDemuxer` takes an init segment (`ftyp` + `moov`), then media
segments (`styp` / `sidx` / `emsg` / `prft`, `moof` + `mdat`) one at a
time. It never seeks and never needs the end of the input; packets
come out as soon as a sample's bytes are there, and a segment's bytes
are released once its packets are out.

```rust
fn play(
    init: &[u8],
    mut fetch: impl FnMut(usize) -> Option<Vec<u8>>,
    codecs: &dyn oxideav_core::CodecResolver,
) -> oxideav_core::Result<()> {
    use oxideav_mp4::{FragmentDemuxer, FragmentEvent};

    let mut dmx = FragmentDemuxer::from_init(init, codecs)?;
    let _streams = dmx.streams(); // codec ids, extradata, sizes, rates
    let mut n = 0;
    while let Some(segment) = fetch(n) {
        // Where it lies on the time line, before reading it.
        let _span = dmx.segment_info(&segment)?.first().and_then(|f| f.span_micros());
        dmx.push_segment(&segment)?;
        // `None`: what was pushed is used up (not the end).
        while let Some(event) = dmx.poll_event()? {
            match event {
                FragmentEvent::Packet(_packet) => { /* to the decoder */ }
                // A new init segment took over: re-read `dmx.streams()`.
                FragmentEvent::StreamParams { .. } => {}
                // `Fragment` (times of the `moof` whose packets follow),
                // `Sidx`, `Emsg`, `Prft`.
                _ => {}
            }
        }
        n += 1;
    }
    dmx.end(); // `Error::Eof` once the last packets are out
    Ok(())
}
```

- **Any chunking.** `push` takes bytes cut anywhere (a download as it
  comes in); `push_segment` says "a box starts here", so a segment
  that stopped short does not take the next one down with it
  (`truncations()` counts them). `FragmentDemuxer::new()` starts
  without an init segment and reads the `moov` when it arrives — a
  fragmented file from its first byte, including one whose `moov`
  lists the first samples itself.
- **A reader instead of pushes.** `FragmentDemuxer::from_reader` pulls
  from any `Read`; it is also what the registry opens as `"dash"` /
  `"cmaf"` (`.m4s`) behind the `Demuxer` trait, where `next_packet`
  returns `Error::NeedMore` when the reader would block and
  `Error::Eof` at its end.
- **Seeks and switches.** `discontinuity()` before a segment that does
  not follow the last one (a fragment without `tfdt` is then not timed
  from the previous one's end), `flush()` to drop what was pushed
  ahead, `set_init()` for another rendition: the change is reported
  between the last packet of the old streams and the first of the new
  (`FragmentEvent::StreamParams`, `stream_params_generation()`), and
  an init segment in the stream itself does the same.
- **Positions.** Fragments that address their data from their own
  `moof` (`default-base-is-moof`, which CMAF requires) read wherever
  the segment came from. For an absolute `base_data_offset`, say where
  the segment lies in its resource with `push_segment_at(offset, ..)`;
  without it such a fragment is refused, not misread.
- **Bounds.** Box sizes, sample counts and sample offsets the input
  does not back cost nothing: `set_max_box_size`,
  `set_max_fragment_samples`, `set_max_buffered_bytes`.
- **CENC** stays the caller's, as with the seekable demuxer: the
  current fragment's `senc` / `saiz` / `saio` / sample-group / `pssh`
  records are at `fragment_senc_records()` and its siblings.

Timestamps, flags and payloads are those the seekable demuxer gives
for the same bytes. What only a complete file states is absent: a
stream's `start_time`, its `duration` when the `moov` leaves it out,
a video stream's `frame_rate`, the gapless figures — and seeking,
which is choosing the segment.

### Mux packets into an MP4

Pass the stream descriptions from your demuxer or encoder and the corresponding encoded packets.

```rust
fn write_mp4(
    streams: &[oxideav_core::StreamInfo],
    packets: &[oxideav_core::Packet],
) -> oxideav_core::Result<()> {
    use oxideav_core::WriteSeek;

    let f = std::fs::File::create("out.mp4")?;
    let ws: Box<dyn WriteSeek> = Box::new(f);
    let mut mux = oxideav_mp4::muxer::open(ws, streams)?;
    mux.write_header()?;
    for pkt in packets { mux.write_packet(pkt)?; }
    mux.write_trailer()?;
    Ok(())
}
```

### Faststart (moov-at-front) layout

```rust
fn write_faststart(
    streams: &[oxideav_core::StreamInfo],
    packets: &[oxideav_core::Packet],
) -> oxideav_core::Result<()> {
    use oxideav_mp4::{BrandPreset, Mp4MuxerOptions};
    let ws: Box<dyn oxideav_core::WriteSeek> = Box::new(std::fs::File::create("out.mp4")?);

    let opts = Mp4MuxerOptions::default()
        .with_brand(BrandPreset::Mp4)
        .with_faststart(true);
    let mut mux = oxideav_mp4::muxer::open_with_options(ws, streams, opts)?;
    mux.write_header()?;
    for pkt in packets { mux.write_packet(pkt)?; }
    mux.write_trailer()?;
    Ok(())
}
```

In faststart mode the muxer buffers mdat in memory and writes
`[ftyp][moov][mdat]` at `write_trailer` time, patching chunk offsets so
the file is streamable from the first byte.

## Limitations

- A stream of movie fragments read through the `Demuxer` trait changes
  its `streams()` when a new init segment arrives, and the trait has
  no event for that: compare
  `FragmentDemuxer::stream_params_generation()` after each packet, or
  read events with `poll_event` / `next_event`.

- In-pipeline CENC decryption — the AES-128 CTR / CBC driver
  exists (`cenc_cipher::decrypt_sample_in_place`, all four §10
  schemes), but the demuxer does not invoke it automatically:
  `read_packet` still yields ciphertext payloads and the caller —
  the party holding the content key for the sample's KID — calls
  the driver per sample. Key acquisition (DRM license exchange
  against the `pssh.SystemID` blob) is out of scope by design.
  (The `senc`-less aux-info carriage is no longer a gap:
  `Mp4Demuxer::resolve_sai_aux_info` fetches and bridges it — see
  the [sample-table notes](ENGINEERING.md#demuxer).)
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
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = oxideav_core::RuntimeContext::new();
    oxideav_mp4::register(&mut ctx);
    // or, with a bare container registry:
    let mut reg = oxideav_core::ContainerRegistry::new();
    oxideav_mp4::register_containers(&mut reg);
    Ok(())
}
```

Registers:

- Demuxer `"mp4"` (also serving `.mp4`, `.m4a`, `.m4v`, `.3gp`, `.mov`,
  `.ismv`): a complete, seekable file.
- Demuxers `"dash"` / `"cmaf"` (`.m4s`): movie fragments read forwards
  only, from an input that need not seek or end (see above). A media
  segment alone has no streams to offer — the init segment comes
  first.
- Muxers `"mp4"`, `"mov"`, `"ismv"`, and the fragmented `"dash"` /
  `"cmaf"` (`.m4s`).
- A content probe that recognises `ftyp` / `wide`+`ftyp` / `moov`.

## License

MIT — see [LICENSE](LICENSE).
