//! Gapless audio timing (Mp4Demuxer::gapless_timing) on the two ways
//! files carry it: the M4A iTunSMPB item, and an edit list with an AAC
//! roll group.

use oxideav_core::{Demuxer, GaplessInfo, RuntimeContext};
use oxideav_mp4::demux::{GaplessSource, GaplessTiming, open_typed};

fn timing(data: &[u8]) -> Option<GaplessTiming> {
    let ctx = RuntimeContext::new();
    open_typed(Box::new(std::io::Cursor::new(data.to_vec())), &ctx.codecs)
        .unwrap()
        .gapless_timing(0)
}

/// The stream's reported sample rate plus the flat `gapless_*` mirror.
fn rate_and_flat(data: &[u8]) -> (Option<u32>, Vec<(String, String)>) {
    let ctx = RuntimeContext::new();
    let d = open_typed(Box::new(std::io::Cursor::new(data.to_vec())), &ctx.codecs).unwrap();
    let s = &d.streams()[0];
    let mut flat: Vec<(String, String)> = s
        .params
        .options
        .iter()
        .filter(|(k, _)| k.starts_with("gapless_"))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    flat.sort();
    (s.params.sample_rate, flat)
}

#[test]
fn m4a_itunsmpb() {
    // macOS's AAC encoder: 50 ms at 48 kHz; afinfo reports
    // 2400 valid frames + 2112 priming + 608 remainder.
    assert_eq!(
        timing(include_bytes!("fixtures/apple-aac-5.1.m4a")),
        Some(GaplessTiming::new(2112, 2400, 608, GaplessSource::ITunSmpb))
    );
    let (rate, flat) = rate_and_flat(include_bytes!("fixtures/apple-aac-5.1.m4a"));
    assert_eq!(rate, Some(48_000));
    assert_eq!(
        flat,
        [
            ("gapless_priming", "2112"),
            ("gapless_remainder", "608"),
            ("gapless_source", "iTunSMPB"),
            ("gapless_valid", "2400"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
    );
}

#[test]
fn m4a_itunsmpb_issue_12_case() {
    // The case reported in #12: 20000 mono samples at 44.1 kHz through
    // macOS's AAC encoder (`afconvert -f m4af -d aac`); afinfo reports
    // 20000 valid frames + 2112 priming + 416 remainder = 22528, i.e.
    // 22 packets of 1024 with no edit list or roll group.
    let data = include_bytes!("fixtures/apple-aac-20000.m4a");
    let t = timing(data).unwrap();
    assert_eq!(
        t,
        GaplessTiming::new(2112, 20000, 416, GaplessSource::ITunSmpb)
    );
    assert_eq!(t.total(), 22 * 1024);
    // The freeform item itself reaches metadata() under its
    // `----:<mean>:<name>` key with the raw value.
    let ctx = RuntimeContext::new();
    let d = open_typed(Box::new(std::io::Cursor::new(data.to_vec())), &ctx.codecs).unwrap();
    let smpb = d
        .metadata()
        .iter()
        .find(|(k, _)| k == "----:com.apple.iTunes:iTunSMPB")
        .map(|(_, v)| v.clone())
        .unwrap();
    assert!(
        smpb.trim_start()
            .starts_with("00000000 00000840 000001A0 0000000000004E20"),
        "{smpb:?}"
    );
    let (rate, flat) = rate_and_flat(data);
    assert_eq!(rate, Some(44_100));
    assert_eq!(
        flat,
        [
            ("gapless_priming", "2112"),
            ("gapless_remainder", "416"),
            ("gapless_source", "iTunSMPB"),
            ("gapless_valid", "20000"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
    );
}

#[test]
fn he_aac_itunsmpb_counts_scale_to_the_reported_rate() {
    // macOS's HE-AAC encoder: 1 s mono at 44.1 kHz, stored with the
    // 22.05 kHz core rate in the `mp4a` entry. afinfo reads the file at
    // 22050 Hz and reports 22050 valid frames + 2112 priming + 1438
    // remainder (25 frames of 1024 core samples). The demuxer reports
    // the 44.1 kHz SBR output rate, so every count doubles with it.
    let data = include_bytes!("fixtures/apple-heaac-mono.m4a");
    let (rate, flat) = rate_and_flat(data);
    assert_eq!(rate, Some(44_100));
    let t = timing(data).unwrap();
    assert_eq!(
        t,
        GaplessTiming::new(4224, 44_100, 2876, GaplessSource::ITunSmpb)
    );
    assert_eq!(t.total(), 50 * 1024);
    assert_eq!(
        flat[1],
        ("gapless_remainder".to_string(), "2876".to_string())
    );
}

#[test]
fn edit_list_with_roll_group() {
    // elst media_time 1024, segment 0.5 s at 48 kHz; afinfo reports
    // 24000 valid frames + 1024 priming + 576 remainder.
    assert_eq!(
        timing(include_bytes!("fixtures/aac-elst-roll.mp4")),
        Some(GaplessTiming::new(
            1024,
            24000,
            576,
            GaplessSource::EditList
        ))
    );
    let (_, flat) = rate_and_flat(include_bytes!("fixtures/aac-elst-roll.mp4"));
    assert_eq!(flat[2], ("gapless_source".to_string(), "elst".to_string()));
}

#[test]
fn no_carrier_means_none() {
    // A PCM track: no iTunSMPB, no roll group — nothing to report, and
    // no `gapless_*` keys either.
    let data = include_bytes!("fixtures/pcm-mono.mov");
    assert_eq!(timing(data), None);
    let (_, flat) = rate_and_flat(data);
    assert!(flat.is_empty());
}

/// The record every container shares: a player reads
/// `params.gapless` without knowing which carriage stated it.
#[test]
fn stream_parameters_carry_the_trim() {
    let info = |data: &[u8]| {
        let ctx = RuntimeContext::new();
        let d = open_typed(Box::new(std::io::Cursor::new(data.to_vec())), &ctx.codecs).unwrap();
        d.streams()[0].params.gapless
    };
    let counts = |priming, valid, padding| {
        GaplessInfo::new()
            .with_priming(priming)
            .with_valid_samples(valid)
            .with_padding(padding)
    };
    // iTunSMPB.
    assert_eq!(
        info(include_bytes!("fixtures/apple-aac-20000.m4a")),
        counts(2112, 20000, 416)
    );
    // An edit list with an AAC roll group.
    assert_eq!(
        info(include_bytes!("fixtures/aac-elst-roll.mp4")),
        counts(1024, 24000, 576)
    );
    assert!(info(include_bytes!("fixtures/pcm-mono.mov")).is_unspecified());
}
