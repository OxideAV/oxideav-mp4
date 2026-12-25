//! Pure-Rust MP4 / ISO Base Media File Format container.
//!
//! Scope: demuxer for probe + remux of audio and video tracks, plus a
//! moov-at-end muxer with optional faststart (moov-at-front) rewrite.
//! Three brand presets are registered: `mp4`, `mov`, and `ismv` — all
//! share one implementation and only differ in their `ftyp` preset.

// Internal plumbing: low-level BMFF box-header reader + FourCC constant
// table. Not part of the stable API (the README documents no `boxes::`
// surface); exposed `pub` only so tests and sibling modules can share it.
#[doc(hidden)]
pub mod boxes;
pub mod cenc;
pub mod cenc_cipher;
pub mod cenc_packager;
// Internal plumbing: sample-entry FourCC -> oxideav codec-id mapping used
// by the demuxer. Not part of the stable API (the README documents no
// `codec_id::` surface); `pub` only so tests can reach it.
mod aac;
#[doc(hidden)]
pub mod codec_id;
pub mod demux;
pub mod emsg;
pub mod fd;
pub mod frag;
pub mod hint;
pub mod muxer;
pub mod options;
mod sample_entries;
pub mod sample_group_entries;
pub mod sample_groups;
pub mod styp;
mod timing;

pub use options::{
    BrandPreset, ChunkPolicy, FragmentCadence, FragmentedOptions, MP4_EPOCH_OFFSET_SECS,
    Mp4MuxerOptions, TrackEditList, TrackGapless, TrackHeaderTimestamps, TrackProtection,
    TrackSampleGroups, TrackTimescale, mp4_secs_from_system_time, mp4_secs_from_unix_secs,
    unix_secs_from_mp4_secs,
};
// The header-timestamp pair is written through `Mp4MuxerOptions` and
// read back off `Mp4Demuxer`, so it belongs at the root alongside the
// options types even though it is defined in `demux`.
pub use demux::HeaderTimestamps;
// The forward-only reader of movie fragments (an init segment, then
// media segments as they arrive).
pub use demux::{FragmentDemuxer, FragmentEvent, FragmentInfo, FragmentTrackInfo};

use oxideav_core::ContainerRegistry;

pub fn register_containers(reg: &mut ContainerRegistry) {
    reg.register_demuxer("mp4", demux::open);
    reg.register_muxer("mp4", muxer::open);
    // Keep the native QuickTime writer when installed. In particular,
    // PCM in MOV uses QuickTime descriptions such as sowt and lpcm,
    // whereas the ISO writer would emit ipcm.
    if !reg.muxer_names().any(|n| n == "mov") {
        reg.register_muxer("mov", muxer::open_mov);
    }
    // `.mov` maps to the "mov" container name, which this crate also
    // muxes. QuickTime movies share the ISO-BMFF box structure the MP4
    // demuxer walks, so install it as the "mov" demuxer too — but only
    // when nothing else has claimed the name: a dedicated QuickTime
    // demuxer (oxideav-mov) registered before us keeps the slot, and one
    // registered after us replaces this alias. Without the alias an
    // MP4-only registry knew `.mov` but could not open one unless the
    // content probe happened to route it to "mp4".
    if !reg.demuxer_names().any(|n| n == "mov") {
        reg.register_demuxer("mov", demux::open);
    }
    reg.register_muxer("ismv", muxer::open_ismv);
    // Fragmented MP4: emit init-segment (ftyp+moov+mvex) then per-fragment
    // styp+moof+mdat. Default cadence: every 2 seconds (see
    // FragmentedOptions::default). Suitable for DASH / HLS / CMAF output
    // when piped through a segment slicer.
    reg.register_muxer("dash", muxer::open_dash);
    reg.register_muxer("cmaf", muxer::open_dash);
    // The same two names read: movie fragments as they arrive, from an
    // input that is only ever read forwards (see
    // `demux::FragmentDemuxer`). A complete file is better opened as
    // "mp4", which can seek in it.
    reg.register_demuxer("dash", demux::open_streaming);
    reg.register_demuxer("cmaf", demux::open_streaming);
    reg.register_extension("mp4", "mp4");
    reg.register_extension("m4a", "mp4");
    reg.register_extension("m4v", "mp4");
    reg.register_extension("mov", "mov");
    reg.register_extension("3gp", "mp4");
    reg.register_extension("ismv", "ismv");
    reg.register_extension("m4s", "dash");
    reg.register_probe("mp4", probe);
}

/// Install the MP4 / MOV / ISMV / DASH / CMAF containers into a
/// [`oxideav_core::RuntimeContext`].
///
/// Convenience wrapper around [`register_containers`] that matches the
/// uniform `register(&mut RuntimeContext)` entry point every sibling
/// crate exposes.
///
/// Also wired into `oxideav_meta::register_all` via the
/// [`oxideav_core::register!`] macro below.
pub fn register(ctx: &mut oxideav_core::RuntimeContext) {
    register_containers(&mut ctx.containers);
}

oxideav_core::register!("mp4", register);

/// `....ftyp` at offset 0 — ISO base media file format. Some files lead
/// with a `wide` or `free` box before `ftyp`, so accept that with a
/// slightly lower confidence.
fn probe(p: &oxideav_core::ProbeData) -> u8 {
    if p.buf.len() < 8 {
        return 0;
    }
    if &p.buf[4..8] == b"ftyp" {
        return 100;
    }
    if p.buf.len() >= 16
        && matches!(&p.buf[4..8], b"wide" | b"free" | b"skip")
        && &p.buf[12..16] == b"ftyp"
    {
        return 90;
    }
    // QuickTime sometimes writes `moov` first, no `ftyp`.
    if &p.buf[4..8] == b"moov" {
        return 50;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_via_runtime_context_installs_container() {
        let mut ctx = oxideav_core::RuntimeContext::new();
        register(&mut ctx);
        assert_eq!(ctx.containers.container_for_extension("mp4"), Some("mp4"));
        assert_eq!(ctx.containers.container_for_extension("mov"), Some("mov"));
        assert_eq!(ctx.containers.container_for_extension("m4s"), Some("dash"));
        // `.m4s` resolves to a container that reads (forwards only)
        // as well as writes.
        assert!(ctx.containers.demuxer_names().any(|n| n == "dash"));
        assert!(ctx.containers.demuxer_names().any(|n| n == "cmaf"));
        // `.mov` resolves to a container that can be demuxed as well as muxed.
        assert!(ctx.containers.demuxer_names().any(|n| n == "mov"));
        assert!(ctx.containers.muxer_names().any(|n| n == "mov"));
    }

    #[test]
    fn mov_alias_does_not_displace_a_registered_quicktime_muxer() {
        let mut reg = ContainerRegistry::new();
        reg.register_muxer("mov", |_, _| {
            Err(oxideav_core::Error::unsupported("sentinel"))
        });
        register_containers(&mut reg);
        let err = reg
            .open_muxer("mov", Box::new(std::io::Cursor::new(Vec::new())), &[])
            .err()
            .expect("sentinel muxer error");
        assert!(err.to_string().contains("sentinel"), "{err}");
    }

    #[test]
    fn mov_alias_does_not_displace_a_registered_quicktime_demuxer() {
        fn other(
            _: Box<dyn oxideav_core::ReadSeek>,
            _: &dyn oxideav_core::CodecResolver,
        ) -> oxideav_core::Result<Box<dyn oxideav_core::Demuxer>> {
            Err(oxideav_core::Error::unsupported("sentinel"))
        }
        let mut reg = ContainerRegistry::new();
        reg.register_demuxer("mov", other);
        register_containers(&mut reg);
        let codecs = oxideav_core::CodecRegistry::new();
        let err = reg
            .open_demuxer("mov", Box::new(std::io::Cursor::new(Vec::new())), &codecs)
            .err()
            .expect("sentinel demuxer error");
        assert!(err.to_string().contains("sentinel"), "{err}");
    }
}
