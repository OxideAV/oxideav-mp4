#![no_main]

//! The forward-only reader of movie fragments
//! (`oxideav_mp4::FragmentDemuxer`): an init segment and media
//! segments, or a fragmented file, as the bytes arrive.
//!
//! Two halves share an input:
//!
//!   * Hostile bytes. The input itself goes through
//!     `exercise_stream`: pushed whole, pushed in chunks, read through
//!     a `Read`, and cut into an init segment and media segments with
//!     a seek, a re-init and a flush in between. Nothing may panic,
//!     allocate for a size the input does not back, or ask for more
//!     after the end — and the chunked read must report exactly what
//!     the whole one does, event for event and error for error, since
//!     what a stream says cannot depend on how its bytes were cut.
//!   * Valid by construction. The input read as a muxing recipe gives
//!     a file our own muxer wrote; when it is fragmented, the
//!     forward-only reader must hand out the packets the seekable
//!     demuxer does. Either way the written file then goes through
//!     the hostile battery too, so the fuzzer starts from inputs deep
//!     inside the fragment tree rather than fishing for a `moof`.
//!
//! Surface: the top-level walk over boxes that may be cut anywhere
//! (8- and 16-byte headers, size 0, sizes past the end), `moov` /
//! `moof` held whole under a cap, `tfhd` bases (explicit, moof,
//! inherited) turned into positions in a byte stream that is being
//! released as it is read, `trun` counts with no bytes behind them,
//! samples that point before, past or far beyond their fragment, and
//! segment boundaries that fall inside a box or a sample.

use libfuzzer_sys::fuzz_target;
use oxideav_mp4_fuzz::{MuxPlan, Recipe, exercise_stream, stream_matches_seekable};

fuzz_target!(|data: &[u8]| {
    exercise_stream(data);

    let mut r = Recipe::new(data);
    let plan = MuxPlan::decode(&mut r);
    let built = plan.run().bytes;
    if built.is_empty() {
        return;
    }
    if plan.is_fragmented() {
        let chunk = 1 + r.u32() as usize % 4096;
        stream_matches_seekable(&built, chunk);
    }
    exercise_stream(&built);
});
