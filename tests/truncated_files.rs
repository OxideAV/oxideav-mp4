//! A file that stops before its end — a partial download, a recording
//! cut off — plays as far as its bytes go, and then says so: the error
//! after the last whole packet is an I/O `UnexpectedEof`, not the
//! `Error::Eof` of a file read to its end.

use std::io::{Cursor, ErrorKind, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

use oxideav_core::{
    CodecId, CodecParameters, Demuxer, Error, NullCodecResolver, Packet, StreamInfo, TimeBase,
    WriteSeek,
};
use oxideav_mp4::Mp4MuxerOptions;
use oxideav_mp4::options::{FragmentCadence, FragmentedOptions};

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

/// Twenty small pictures, a key frame every fifth.
fn movie(options: Mp4MuxerOptions) -> Vec<u8> {
    let time_base = TimeBase::new(1, 25);
    let mut params = CodecParameters::video(CodecId::new("mjpeg"));
    params.width = Some(16);
    params.height = Some(16);
    let stream = StreamInfo {
        index: 0,
        time_base,
        duration: None,
        start_time: Some(0),
        params,
    };
    let sink = Sink::default();
    let out: Box<dyn WriteSeek> = Box::new(sink.clone());
    let mut m = oxideav_mp4::muxer::open_with_options(out, &[stream], options).unwrap();
    m.write_header().unwrap();
    for i in 0..20i64 {
        let mut p = Packet::new(0, time_base, vec![i as u8 + 1; 20 + i as usize]);
        p.pts = Some(i);
        p.dts = Some(i);
        p.duration = Some(1);
        p.flags.keyframe = i % 5 == 0;
        m.write_packet(&p).unwrap();
    }
    m.write_trailer().unwrap();
    drop(m);
    let bytes = sink.0.lock().unwrap();
    bytes.get_ref().clone()
}

/// `(offset, type)` of every top-level box, and the file's end.
fn boxes(file: &[u8]) -> Vec<(usize, [u8; 4])> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < file.len() {
        out.push((at, file[at + 4..at + 8].try_into().unwrap()));
        at += u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
    }
    assert_eq!(at, file.len());
    out.push((at, *b"end "));
    out
}

fn is_cut(e: &Error) -> bool {
    matches!(e, Error::Io(io) if io.kind() == ErrorKind::UnexpectedEof)
}

/// The packets up to the first error, and that error.
fn play(file: &[u8]) -> Result<(Vec<Vec<u8>>, Error), Error> {
    let input = Box::new(Cursor::new(file.to_vec()));
    let mut d = oxideav_mp4::demux::open_typed(input, &NullCodecResolver)?;
    let mut packets = Vec::new();
    loop {
        match d.next_packet() {
            Ok(p) => packets.push(p.data),
            Err(e) => {
                // However often it is asked, the reader gets to the end.
                assert!((0..50).any(|_| d.next_packet().is_err_and(|e| e.is_eof())));
                return Ok((packets, e));
            }
        }
    }
}

fn fragmented() -> Mp4MuxerOptions {
    let fragments = FragmentedOptions::default().with_cadence(FragmentCadence::EveryNPackets(5));
    Mp4MuxerOptions::default().with_fragmented(Some(fragments))
}

#[test]
fn a_whole_file_ends_cleanly() {
    let faststart = Mp4MuxerOptions::default().with_faststart(true);
    for options in [Mp4MuxerOptions::default(), faststart, fragmented()] {
        let mut file = movie(options);
        let (packets, end) = play(&file).unwrap();
        assert_eq!(packets.len(), 20);
        assert!(end.is_eof(), "{end}");
        // A few zero bytes after the last box are padding.
        file.extend([0; 4]);
        let (packets, end) = play(&file).unwrap();
        assert_eq!(packets.len(), 20);
        assert!(end.is_eof(), "{end}");
    }
}

#[test]
fn movie_header_first() {
    let file = movie(Mp4MuxerOptions::default().with_faststart(true));
    let (whole, _) = play(&file).unwrap();
    let boxes = boxes(&file);
    let mdat = boxes.iter().find(|b| &b.1 == b"mdat").unwrap().0;
    let mut partial = 0;
    for cut in mdat..file.len() {
        let (packets, end) = play(&file[..cut]).unwrap();
        assert!(packets.len() < whole.len());
        assert_eq!(packets, whole[..packets.len()], "cut {cut}");
        assert!(is_cut(&end), "cut {cut}: {end}");
        partial += usize::from(!packets.is_empty());
    }
    assert!(partial > 0);
}

#[test]
fn movie_header_last() {
    let file = movie(Mp4MuxerOptions::default());
    let boxes = boxes(&file);
    let moov = boxes.iter().find(|b| &b.1 == b"moov").unwrap().0;
    let mdat = boxes.iter().find(|b| &b.1 == b"mdat").unwrap().0;
    assert!(mdat < moov);
    // Nothing says where the pictures are; the error says why.
    for cut in (mdat + 16..file.len()).filter(|&c| !(moov..moov + 8).contains(&c)) {
        let e = play(&file[..cut]).expect_err("no movie header");
        assert!(is_cut(&e), "cut {cut}: {e}");
    }
}

#[test]
fn fragmented_movie() {
    let file = movie(fragmented());
    let (whole, _) = play(&file).unwrap();
    let boxes = boxes(&file);
    let moov = boxes.iter().position(|b| &b.1 == b"moov").unwrap();
    let mut counts = std::collections::BTreeSet::new();
    for cut in boxes[moov + 1].0..file.len() {
        let (packets, end) = play(&file[..cut]).unwrap();
        assert_eq!(packets, whole[..packets.len()], "cut {cut}");
        counts.insert(packets.len());
        // Between two boxes the file is whole as far as it goes —
        // unless a fragment's header is there without its media.
        let boundary = boxes.iter().position(|b| b.0 == cut);
        let clean = boundary.is_some_and(|k| &boxes[k - 1].1 != b"moof");
        assert_eq!(end.is_eof(), clean, "cut {cut}: {end}");
        assert_eq!(is_cut(&end), !clean, "cut {cut}: {end}");
    }
    // Cut inside a later fragment, the earlier ones still play.
    assert!(
        counts.is_superset(&[0, 5, 7, 10, 15, 20].into()),
        "{counts:?}"
    );
}
