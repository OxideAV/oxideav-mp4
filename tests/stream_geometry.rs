//! The typed picture description of a video stream —
//! `CodecParameters::geometry` and `color_signal` — from the track and
//! movie header matrices (ISO/IEC 14496-12 §6.2.2, §8.3.2) and the
//! sample entry's `pasp`, `clap`, `fiel` and `colr` boxes.
//!
//! Files are built box by box; one test also asks `ffprobe`, when it is
//! on the PATH, which way it reads the same rotated file.

use std::io::Cursor;

use oxideav_core::geometry::{DisplayOrientation, FieldOrder};
use oxideav_core::{CodecParameters, ColorRange, Demuxer, NullCodecResolver, Rational};

const IDENTITY: [i32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
/// The matrix a phone held upright stores with its landscape sensor
/// picture: x' = height - y, y' = x — a clockwise quarter turn.
const fn quarter_turn_cw(height: i32) -> [i32; 9] {
    [0, 0x10000, 0, -0x10000, 0, 0, height << 16, 0, 0x4000_0000]
}

fn boxed(fourcc: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((8 + body.len()) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(fourcc);
    out.extend_from_slice(body);
    out
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn put_matrix(body: &mut [u8], at: usize, m: &[i32; 9]) {
    let (slots, _) = body[at..at + 36].as_chunks_mut::<4>();
    for (slot, v) in slots.iter_mut().zip(m) {
        *slot = v.to_be_bytes();
    }
}

/// One video track of one sample.
struct Movie {
    entry_size: (u16, u16),
    /// `tkhd` presentation size, whole pixels.
    track_size: (u32, u32),
    track_matrix: [i32; 9],
    movie_matrix: [i32; 9],
    /// Boxes after the sample entry's fixed fields.
    extensions: Vec<u8>,
}

impl Movie {
    fn new(w: u16, h: u16) -> Self {
        Self {
            entry_size: (w, h),
            track_size: (u32::from(w), u32::from(h)),
            track_matrix: IDENTITY,
            movie_matrix: IDENTITY,
            extensions: Vec::new(),
        }
    }

    fn with(mut self, fourcc: &[u8; 4], body: &[u8]) -> Self {
        self.extensions.extend(boxed(fourcc, body));
        self
    }

    fn bytes(&self) -> Vec<u8> {
        let ftyp = boxed(b"ftyp", b"isom\0\0\x02\0isommp41");
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&40u32.to_be_bytes());
        put_matrix(&mut mvhd, 36, &self.movie_matrix);
        mvhd[96..].copy_from_slice(&2u32.to_be_bytes());
        let mut tkhd = vec![0u8; 84];
        tkhd[3] = 7;
        tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
        tkhd[20..24].copy_from_slice(&40u32.to_be_bytes());
        put_matrix(&mut tkhd, 40, &self.track_matrix);
        tkhd[76..80].copy_from_slice(&(self.track_size.0 << 16).to_be_bytes());
        tkhd[80..84].copy_from_slice(&(self.track_size.1 << 16).to_be_bytes());
        let mdhd = words(&[0, 0, 0, 1000, 40, 0x55C4_0000]);
        let mut hdlr = vec![0u8; 25];
        hdlr[8..12].copy_from_slice(b"vide");
        let mut entry = vec![0u8; 78];
        entry[7] = 1;
        entry[24..26].copy_from_slice(&self.entry_size.0.to_be_bytes());
        entry[26..28].copy_from_slice(&self.entry_size.1.to_be_bytes());
        entry.extend_from_slice(&self.extensions);
        let mut stsd = words(&[0, 1]);
        stsd.extend(boxed(b"mp4v", &entry));
        let dref = [words(&[0, 1]), boxed(b"url ", &words(&[1]))].concat();
        let moov = |mdat_at: u32| {
            let stbl = [
                boxed(b"stsd", &stsd),
                boxed(b"stts", &words(&[0, 1, 1, 40])),
                boxed(b"stsc", &words(&[0, 1, 1, 1, 1])),
                boxed(b"stsz", &words(&[0, 4, 1])),
                boxed(b"stco", &words(&[0, 1, mdat_at])),
            ]
            .concat();
            let minf = [
                boxed(b"vmhd", &words(&[1, 0, 0])),
                boxed(b"dinf", &boxed(b"dref", &dref)),
                boxed(b"stbl", &stbl),
            ]
            .concat();
            let mdia = [
                boxed(b"mdhd", &mdhd),
                boxed(b"hdlr", &hdlr),
                boxed(b"minf", &minf),
            ]
            .concat();
            let trak = [boxed(b"tkhd", &tkhd), boxed(b"mdia", &mdia)].concat();
            boxed(
                b"moov",
                &[boxed(b"mvhd", &mvhd), boxed(b"trak", &trak)].concat(),
            )
        };
        let at = ftyp.len() + moov(0).len() + 8;
        [ftyp, moov(at as u32), boxed(b"mdat", &[0, 0, 1, 0xB6])].concat()
    }

    fn params(&self) -> CodecParameters {
        let input = Box::new(Cursor::new(self.bytes()));
        let d = oxideav_mp4::demux::open_typed(input, &NullCodecResolver).unwrap();
        d.streams()[0].params.clone()
    }
}

#[test]
fn an_ordinary_movie_says_nothing() {
    let p = Movie::new(1920, 1080).params();
    assert!(p.geometry.is_unspecified(), "{:?}", p.geometry);
    assert!(p.color_signal.is_unspecified());
}

#[test]
fn upright_phone_clip_is_turned_clockwise() {
    let mut m = Movie::new(1920, 1080);
    m.track_matrix = quarter_turn_cw(1080);
    let p = m.params();
    assert_eq!(
        p.geometry.orientation(),
        Some(DisplayOrientation::rotated_cw(1))
    );
    assert_eq!(p.display_size(), Some((1080, 1920)));
    // The stored values survive, translation included.
    assert_eq!(
        p.geometry.display_matrix.unwrap().to_fixed(),
        m.track_matrix
    );
}

/// `ffprobe` states a rotation counter-clockwise: the same file reads
/// as -90 there and as a clockwise quarter turn here.
#[test]
fn rotation_direction_matches_ffprobe() {
    let mut m = Movie::new(64, 32);
    m.track_matrix = quarter_turn_cw(32);
    let path = std::env::temp_dir().join(format!("oxideav-mp4-rot-{}.mp4", std::process::id()));
    std::fs::write(&path, m.bytes()).unwrap();
    let out = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream_side_data=rotation"])
        .args(["-of", "csv=p=0"])
        .arg(&path)
        .output();
    let _ = std::fs::remove_file(&path);
    let Ok(out) = out else {
        eprintln!("skip: no ffprobe on the PATH");
        return;
    };
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "-90");
    assert_eq!(m.params().geometry.orientation().unwrap().degrees_cw(), 90);
}

#[test]
fn track_and_movie_matrices_compose() {
    let mut m = Movie::new(64, 32);
    m.movie_matrix = quarter_turn_cw(32);
    let turned = |m: &Movie| m.params().geometry.orientation().unwrap().degrees_cw();
    assert_eq!(turned(&m), 90);
    m.track_matrix = quarter_turn_cw(32);
    assert_eq!(turned(&m), 180);
    // Headers left all zero state no matrix.
    m.track_matrix = [0; 9];
    m.movie_matrix = [0; 9];
    assert_eq!(m.params().geometry.display_matrix, None);
}

#[test]
fn pixel_aspect_from_pasp_else_from_the_track_size() {
    let mut m = Movie::new(720, 576).with(b"pasp", &words(&[64, 45]));
    let p = m.params();
    assert_eq!(p.geometry.pixel_aspect, Some(Rational::new(64, 45)));
    assert_eq!(p.display_size(), Some((1024, 576)));
    // No box: a 1024x576 track stretches its 720x576 pictures.
    m.extensions.clear();
    m.track_size = (1024, 576);
    assert_eq!(
        m.params().geometry.pixel_aspect,
        Some(Rational::new(64, 45))
    );
    // Neither a malformed box nor a track without a size states one.
    let mut m = Movie::new(720, 576).with(b"pasp", &words(&[64, 0]));
    m.track_size = (0, 0);
    assert_eq!(m.params().geometry.pixel_aspect, None);
}

#[test]
fn clean_aperture_with_a_signed_offset() {
    let clap = [1920, 1, 1080, 1, 0, 1, (-4i32) as u32, 1];
    let p = Movie::new(1920, 1088).with(b"clap", &words(&clap)).params();
    let rect = p.geometry.clean_aperture.unwrap().rect_in(1920, 1088);
    assert_eq!(rect.unwrap().to_integer(), Some((0, 0, 1920, 1080)));
    assert_eq!(p.display_size(), Some((1920, 1080)));
    // A zero denominator is not an aperture.
    let p = Movie::new(1920, 1088)
        .with(b"clap", &words(&[1920, 0, 1080, 1, 0, 1, 0, 1]))
        .params();
    assert_eq!(p.geometry.clean_aperture, None);
}

#[test]
fn field_order_from_fiel() {
    for (body, want) in [
        ([1, 0], FieldOrder::Progressive),
        ([2, 1], FieldOrder::TopFirst),
        ([2, 6], FieldOrder::BottomFirst),
        ([2, 14], FieldOrder::TopDisplayedBottomStored),
    ] {
        let p = Movie::new(1920, 1080).with(b"fiel", &body).params();
        assert_eq!(p.geometry.field_order, want);
    }
}

#[test]
fn colour_signal_from_colr() {
    let code_points = |p: &CodecParameters| {
        let s = p.color_signal;
        (s.primaries.0, s.transfer.0, s.matrix.0, s.range)
    };
    let nclx = |flag: u8| [&b"nclx"[..], &[0, 9, 0, 16, 0, 9, flag]].concat();
    let p = Movie::new(64, 32).with(b"colr", &nclx(0)).params();
    assert_eq!(code_points(&p), (9, 16, 9, ColorRange::Limited));
    let p = Movie::new(64, 32).with(b"colr", &nclx(0x80)).params();
    assert_eq!(code_points(&p), (9, 16, 9, ColorRange::Full));
    // QuickTime's form has no range flag.
    let p = Movie::new(64, 32)
        .with(b"colr", b"nclc\0\x01\0\x01\0\x01")
        .params();
    assert_eq!(code_points(&p), (1, 1, 1, ColorRange::Unspecified));
    let p = Movie::new(64, 32).with(b"colr", b"nclc\0\x01").params();
    assert!(p.color_signal.is_unspecified());
}

/// The forward-only reader states the same geometry and colour signal
/// as the seekable demuxer: both are the `moov`'s to say.
#[test]
fn forward_only_reader_states_the_same() {
    let colr = [&b"nclx"[..], &[0, 9, 0, 16, 0, 9, 0x80]].concat();
    let mut m = Movie::new(1920, 1080)
        .with(b"pasp", &words(&[4, 3]))
        .with(b"fiel", &[2, 6])
        .with(b"colr", &colr);
    m.track_matrix = quarter_turn_cw(1080);
    let want = m.params();
    assert_eq!(
        want.geometry.orientation(),
        Some(DisplayOrientation::rotated_cw(1))
    );
    let input = Box::new(Cursor::new(m.bytes()));
    let d = oxideav_mp4::FragmentDemuxer::from_reader(input, &NullCodecResolver).unwrap();
    let got = &d.streams()[0].params;
    assert_eq!(got.geometry, want.geometry);
    assert_eq!(got.color_signal, want.color_signal);
}
