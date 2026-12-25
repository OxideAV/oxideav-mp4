//! Shared by the test binaries: hold the two ways the demuxer reads a
//! movie's sample tables — on demand, and expanded at open — against
//! each other.

use std::io::Cursor;

use oxideav_core::{Demuxer, NullCodecResolver, Packet};

fn brief(p: &Packet) -> String {
    format!(
        "s{} pts {:?} dts {:?} dur {:?} key {} discard {} len {} sum {}",
        p.stream_index,
        p.pts,
        p.dts,
        p.duration,
        p.flags.keyframe,
        p.flags.discard,
        p.data.len(),
        p.data
            .iter()
            .fold(0u32, |a, &b| a.wrapping_mul(31).wrapping_add(u32::from(b))),
    )
}

/// Open `bytes` both ways and compare everything a caller can see:
/// the streams, every packet in order, the per-stream sample lists,
/// the chapters, and — for `seeks` targets spread over each stream,
/// plus the edges — where a seek lands and the packets that follow
/// it. `Ok(false)` when the file does not open (either way).
pub fn open_modes_agree(bytes: &[u8], seeks: usize) -> Result<bool, String> {
    let open = |expanded: bool| {
        let input = Box::new(Cursor::new(bytes.to_vec()));
        if expanded {
            oxideav_mp4::demux::open_typed_expanded(input, &NullCodecResolver)
        } else {
            oxideav_mp4::demux::open_typed(input, &NullCodecResolver)
        }
    };
    let (mut a, mut b) = match (open(false), open(true)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(_), Err(_)) => return Ok(false),
        (a, b) => {
            return Err(format!(
                "one way opens, the other does not: {:?} / {:?}",
                a.err().map(|e| e.to_string()),
                b.err().map(|e| e.to_string())
            ));
        }
    };
    if format!("{:?}", a.streams()) != format!("{:?}", b.streams()) {
        return Err(format!(
            "streams differ:\n{:?}\n{:?}",
            a.streams(),
            b.streams()
        ));
    }
    if format!("{:?}", a.chapters()) != format!("{:?}", b.chapters()) {
        return Err("chapters differ".into());
    }
    if a.metadata() != b.metadata() {
        return Err("metadata differ".into());
    }
    let streams = a.streams().len() as u32;
    let mut ends = vec![(i64::MAX, i64::MIN); streams as usize];
    for i in 0..streams {
        let (sa, sb) = (a.samples(i), b.samples(i));
        if format!("{sa:?}") != format!("{sb:?}") {
            return Err(format!("stream {i}: sample lists differ"));
        }
    }
    let mut count = 0usize;
    loop {
        match (a.next_packet(), b.next_packet()) {
            (Ok(pa), Ok(pb)) => {
                if brief(&pa) != brief(&pb) || pa.data != pb.data {
                    return Err(format!(
                        "packet {count} differs:\n{}\n{}",
                        brief(&pa),
                        brief(&pb)
                    ));
                }
                if a.sample_description_index_of_last_packet()
                    != b.sample_description_index_of_last_packet()
                {
                    return Err(format!("packet {count}: sample description index differs"));
                }
                if let Some(p) = pa.pts {
                    let e = &mut ends[pa.stream_index as usize];
                    *e = (e.0.min(p), e.1.max(p));
                }
                count += 1;
            }
            (Err(ea), Err(eb)) => {
                if ea.is_eof() != eb.is_eof() {
                    return Err(format!("packet {count}: {ea} / {eb}"));
                }
                if ea.is_eof() {
                    break;
                }
                // A sample the file does not back: both report it and
                // move on.
                count += 1;
                if count > 10_000_000 {
                    return Err("endless errors".into());
                }
            }
            (ra, rb) => {
                return Err(format!(
                    "packet {count}: {:?} / {:?}",
                    ra.map(|p| brief(&p)).map_err(|e| e.to_string()),
                    rb.map(|p| brief(&p)).map_err(|e| e.to_string())
                ));
            }
        }
    }
    for i in 0..streams {
        let (lo, hi) = ends[i as usize];
        let mut targets = vec![i64::MIN, -1, 0, 1, i64::MAX];
        if lo <= hi {
            let span = (hi - lo).max(1);
            targets.extend([lo - 1, lo, lo + 1, hi - 1, hi, hi + 1]);
            for k in 0..seeks as i64 {
                targets.push(lo + (k * 7919 % seeks as i64) * span / seeks as i64);
            }
        }
        for target in targets {
            let (ra, rb) = (a.seek_to(i, target), b.seek_to(i, target));
            match (ra, rb) {
                (Ok(x), Ok(y)) if x == y => {}
                (Err(_), Err(_)) => continue,
                (x, y) => {
                    return Err(format!(
                        "stream {i}: seek to {target} lands at {:?} / {:?}",
                        x.map_err(|e| e.to_string()),
                        y.map_err(|e| e.to_string())
                    ));
                }
            }
            for k in 0..2 * streams as usize + 3 {
                match (a.next_packet(), b.next_packet()) {
                    (Ok(pa), Ok(pb)) if brief(&pa) == brief(&pb) => {}
                    (Err(_), Err(_)) => break,
                    (ra, rb) => {
                        return Err(format!(
                            "stream {i}: packet {k} after a seek to {target}:\n{:?}\n{:?}",
                            ra.map(|p| brief(&p)).map_err(|e| e.to_string()),
                            rb.map(|p| brief(&p)).map_err(|e| e.to_string())
                        ));
                    }
                }
            }
        }
    }
    Ok(true)
}

/// Read `bytes` through the forward-only reader, pushed `chunk` at a
/// time, and hold its packets against the seekable demuxer's: the
/// same ones in the same order. `Ok(false)` when the file is not one a
/// forward-only read can take (its sample data precedes the `moov`
/// that lists it, or the `moov` lists more samples than such a read
/// keeps) — which the reader must say, not get wrong.
#[allow(dead_code)]
pub fn forward_only_agrees(bytes: &[u8], chunk: usize) -> Result<bool, String> {
    use oxideav_core::Error;
    let mut seekable = match oxideav_mp4::demux::open_typed(
        Box::new(Cursor::new(bytes.to_vec())),
        &NullCodecResolver,
    ) {
        Ok(d) => d,
        Err(_) => return Ok(false),
    };
    let mut want = Vec::new();
    loop {
        match seekable.next_packet() {
            Ok(p) => want.push(brief(&p)),
            Err(e) if e.is_eof() => break,
            Err(e) => want.push(format!("error: {e}")),
        }
    }
    let mut d = oxideav_mp4::FragmentDemuxer::new();
    let mut got = Vec::new();
    let mut refused = false;
    let mut read = |d: &mut oxideav_mp4::FragmentDemuxer| -> Result<bool, String> {
        loop {
            match d.poll_packet() {
                Ok(Some(p)) => got.push(brief(&p)),
                Ok(None) => return Ok(false),
                Err(Error::Eof) => return Ok(true),
                Err(Error::Unsupported(_)) => refused = true,
                Err(e) => return Err(format!("forward-only: {e}")),
            }
        }
    };
    for part in bytes.chunks(chunk.max(1)) {
        d.push(part).map_err(|e| e.to_string())?;
        if read(&mut d)? {
            return Err("forward-only: end before the input's".into());
        }
    }
    d.end();
    if !read(&mut d)? {
        return Err("forward-only: asks for more after the end".into());
    }
    if refused {
        return Ok(false);
    }
    if got.len() != want.len() {
        return Err(format!(
            "forward-only: {} packets, seekable {}",
            got.len(),
            want.len()
        ));
    }
    if let Some(n) = (0..got.len()).find(|&n| got[n] != want[n]) {
        return Err(format!(
            "forward-only packet {n} differs:\n{}\n{}",
            got[n], want[n]
        ));
    }
    Ok(true)
}
