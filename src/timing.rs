//! The muxer's timing model: which media timescale a track gets, and
//! how packet timestamps become decode times, decode deltas and
//! composition offsets in it.
//!
//! # The media timescale of a track (`mdhd`, ISO/IEC 14496-12 §8.4.2)
//!
//! In this order:
//!
//! 1. the caller's [`TrackTimescale`](crate::options::TrackTimescale)
//!    for the stream, when there is one; else the stream's own
//!    `mp4.timescale` option (`StreamInfo::params.options`), which
//!    reaches a muxer opened through the container registry;
//! 2. an audio stream: its sample rate, so a tick is one audio frame;
//! 3. the stream's own clock — the denominator of its reduced time
//!    base (`1/24` → 24, `1001/30000` → 30000, `1/90000` → 90000) — so
//!    every timestamp the stream hands over is a whole number of ticks;
//! 4. a clock that cannot be used as it is (no time base, or one finer
//!    than 10 MHz, where a 32-bit sample duration lasts minutes): a
//!    multiple of the frame rate's numerator when the stream states a
//!    frame rate (24 → 12288, 30000/1001 → 30000), so frames of that
//!    rate are whole ticks;
//! 5. 90000.
//!
//! # Decode times
//!
//! A sample table stores a duration per sample and derives every decode
//! time by summing them (§8.6.1.2), so the durations written are the
//! steps between the decode times of the packets — not the packets'
//! own `duration` fields, which need not add up to their timestamps (a
//! millisecond clock at 24000/1001 fps states 42, 42, 41, …; variable
//! frame durations under reordering state presentation-order steps).
//! Each decode time is converted on its own, rounded to the nearest
//! tick, and a sample's duration is the difference between two of
//! those: rounding never accumulates. The last sample of a track has no
//! successor: it gets its stated duration, else the duration of the
//! sample before it, else one frame period when the frame rate is
//! known, else one tick.
//!
//! A packet without timestamps continues from the end of the packet
//! before it. Timestamps that do not advance (a source stamping every
//! packet 0) fall back to the stated durations.

use oxideav_core::{Error, MediaType, Packet, Rational, Result, StreamInfo, TimeBase};

/// Finest stream clock written as it is (ticks a second).
const FINEST_CLOCK: i64 = 10_000_000;
/// The media timescale of a stream with no usable clock or frame rate.
const DEFAULT_CLOCK: u32 = 90_000;
/// A frame-rate-derived timescale is at least this fine.
const FRAME_CLOCK_FLOOR: u64 = 10_000;

/// The stream option that names a media timescale.
pub(crate) const TIMESCALE_OPTION: &str = "mp4.timescale";

/// The media timescale the caller chose for `stream`: `chosen` (from
/// the muxer options), else the stream's own [`TIMESCALE_OPTION`]. A
/// stream option that is not a positive 32-bit integer is an error.
pub(crate) fn chosen_timescale(stream: &StreamInfo, chosen: Option<u32>) -> Result<Option<u32>> {
    if chosen.is_some() {
        return Ok(chosen);
    }
    match stream.params.options.get(TIMESCALE_OPTION) {
        None => Ok(None),
        Some(text) => match text.trim().parse::<u32>() {
            Ok(scale) if scale > 0 => Ok(Some(scale)),
            _ => Err(Error::invalid(format!(
                "mp4 muxer: stream {} option {TIMESCALE_OPTION}={text:?} is not a positive \
                 32-bit integer",
                stream.index
            ))),
        },
    }
}

pub(crate) fn gcd(a: u64, b: u64) -> u64 {
    let (mut a, mut b) = (a, b);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

/// The media timescale of `stream` by the rule in the module
/// documentation.
pub(crate) fn media_timescale(stream: &StreamInfo, chosen: Option<u32>) -> u32 {
    if let Some(scale) = chosen.filter(|&s| s > 0) {
        return scale;
    }
    if stream.params.media_type == MediaType::Audio
        && let Some(rate) = stream.params.sample_rate.filter(|&r| r > 0)
    {
        return rate;
    }
    let tb = stream.time_base.as_rational();
    if tb.num > 0 && tb.den > 0 {
        let den = tb.den as u64 / gcd(tb.num as u64, tb.den as u64);
        if den <= FINEST_CLOCK as u64 {
            return den as u32;
        }
    }
    stream
        .params
        .frame_rate
        .and_then(frame_clock)
        .unwrap_or(DEFAULT_CLOCK)
}

/// The smallest power-of-two multiple of a frame rate's numerator that
/// is at least [`FRAME_CLOCK_FLOOR`]: a clock on which a frame of that
/// rate is a whole number of ticks.
fn frame_clock(rate: Rational) -> Option<u32> {
    if rate.num <= 0 || rate.den <= 0 {
        return None;
    }
    let num = rate.num as u64 / gcd(rate.num as u64, rate.den as u64);
    let mut scale = num;
    while scale < FRAME_CLOCK_FLOOR {
        scale *= 2;
    }
    u32::try_from(scale)
        .ok()
        .filter(|&s| s <= FINEST_CLOCK as u32)
}

/// `value * num / den` rounded to the nearest integer, halves up.
fn mul_div_round(value: i128, num: i128, den: i128) -> Option<i128> {
    let prod = value.checked_mul(num)?.checked_mul(2)?.checked_add(den)?;
    Some(prod.div_euclid(den.checked_mul(2)?))
}

/// `value` ticks of `from_scale` in ticks of `to_scale`, to the nearest.
pub(crate) fn rescale_round(value: u64, from_scale: u32, to_scale: u32) -> u64 {
    if from_scale == 0 || from_scale == to_scale {
        return value;
    }
    let prod = u128::from(value) * u128::from(to_scale) * 2 + u128::from(from_scale);
    (prod / (u128::from(from_scale) * 2)).min(u128::from(u64::MAX)) as u64
}

/// The movie timescale on which whole ticks of every given media
/// timescale are whole ticks too — their least common multiple, taken
/// up to millisecond resolution — or `None` when that does not fit the
/// 32-bit field.
pub(crate) fn common_timescale(scales: impl IntoIterator<Item = u32>) -> Option<u32> {
    let mut lcm: u64 = 1;
    let mut any = false;
    for s in scales {
        if s == 0 {
            continue;
        }
        any = true;
        lcm = lcm / gcd(lcm, u64::from(s)) * u64::from(s);
        if lcm > u64::from(u32::MAX) {
            return None;
        }
    }
    if !any {
        return None;
    }
    let scaled = lcm * 1000u64.div_ceil(lcm);
    u32::try_from(scaled).ok()
}

/// What [`TrackClock::push`] reports for one packet.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stamped {
    /// The duration of the sample before this one, final now that this
    /// one's decode time is known. `None` for the first sample.
    pub(crate) prev_delta: Option<u32>,
    /// Decode time of this sample on the media timeline, in ticks (the
    /// first sample's is the track's origin, not necessarily 0).
    pub(crate) dts: i64,
    /// Presentation time in ticks, when the packet has one.
    pub(crate) pts: Option<i64>,
    /// The packet stated both a presentation and a decode time: the
    /// difference between `pts` and `dts` is a composition offset.
    pub(crate) reorderable: bool,
    /// End of the presentation interval (`pts + duration`) when the
    /// packet states both.
    pub(crate) stated_end: Option<i64>,
    /// The packet stated its duration.
    pub(crate) stated: bool,
    /// This sample's duration if no sample follows it.
    pub(crate) provisional: u32,
}

/// Units of one time base to ticks of one timescale: `mul / div`,
/// reduced.
#[derive(Clone, Copy, Debug)]
struct Conversion {
    tb: TimeBase,
    mul: i128,
    div: i128,
    /// The time base is no clock (zero or negative): values are ticks.
    identity: bool,
    /// Both factors fit 31 bits: values that do too convert in 64-bit
    /// arithmetic.
    small: bool,
}

impl Conversion {
    fn new(tb: TimeBase, scale: u32) -> Self {
        let r = tb.as_rational();
        if r.num <= 0 || r.den <= 0 || scale == 0 {
            return Self {
                tb,
                mul: 1,
                div: 1,
                identity: true,
                small: true,
            };
        }
        let mul = i128::from(r.num) * i128::from(scale);
        let div = i128::from(r.den);
        let g = {
            let (mut a, mut b) = (mul, div);
            while b != 0 {
                (a, b) = (b, a % b);
            }
            a.max(1)
        };
        let (mul, div) = (mul / g, div / g);
        Self {
            tb,
            mul,
            div,
            identity: false,
            small: mul < (1 << 31) && div < (1 << 31),
        }
    }

    /// `value` in ticks, to the nearest (halves up).
    fn tick(&self, value: i64) -> Result<i64> {
        if self.identity {
            return Ok(value);
        }
        if self.small && (-(1 << 30)..(1 << 30)).contains(&value) {
            let (mul, div) = (self.mul as i64, self.div as i64);
            return Ok(if div == 1 {
                value * mul
            } else {
                (2 * value * mul + div).div_euclid(2 * div)
            });
        }
        mul_div_round(i128::from(value), self.mul, self.div)
            .and_then(|t| i64::try_from(t).ok())
            .ok_or_else(|| Error::invalid("mp4 muxer: timestamp out of range"))
    }
}

/// The decode timeline of one track being written.
#[derive(Clone, Debug)]
pub(crate) struct TrackClock {
    scale: u32,
    /// One frame period in ticks, when the stream states a frame rate.
    frame_ticks: Option<u32>,
    last: Option<Last>,
    /// Decode tick of the first sample.
    origin: Option<i64>,
    /// Final duration of the sample before `last`.
    settled: Option<u32>,
    /// The conversion of the time base seen last.
    conversion: Conversion,
}

#[derive(Clone, Copy, Debug)]
struct Last {
    /// Decode time in the units of `tb`, when it is known in them.
    value: Option<i64>,
    tb: TimeBase,
    /// Stated duration in the units of `tb`.
    duration: Option<i64>,
    tick: i64,
    provisional: u32,
}

impl TrackClock {
    pub(crate) fn new(stream: &StreamInfo, scale: u32) -> Self {
        let frame_ticks = stream
            .params
            .frame_rate
            .filter(|r| r.num > 0 && r.den > 0)
            .and_then(|r| {
                mul_div_round(i128::from(scale), i128::from(r.den), i128::from(r.num))
                    .and_then(|t| u32::try_from(t).ok())
            })
            .filter(|&t| t > 0);
        Self {
            scale,
            frame_ticks,
            last: None,
            origin: None,
            settled: None,
            conversion: Conversion::new(stream.time_base, scale),
        }
    }

    /// The decode tick of the first sample: media time 0 of the track.
    pub(crate) fn origin(&self) -> Option<i64> {
        self.origin
    }

    /// The conversion for `tb`, computed once per run of packets on
    /// the same time base.
    fn conversion(&mut self, tb: TimeBase) -> Conversion {
        if self.conversion.tb != tb {
            self.conversion = Conversion::new(tb, self.scale);
        }
        self.conversion
    }

    /// Place one packet on the timeline.
    pub(crate) fn push(&mut self, packet: &Packet) -> Result<Stamped> {
        let range = || Error::invalid("mp4 muxer: timestamp out of range");
        let tb = packet.time_base;
        let conv = self.conversion(tb);
        let given = packet.dts.or(packet.pts);
        let duration = packet.duration.filter(|&d| d >= 0);
        // The nearest tick to this packet's own decode time, when it
        // has one.
        let own = given.map(|v| conv.tick(v)).transpose()?;
        let (value, tick, prev_delta) = match self.last {
            None => (Some(given.unwrap_or(0)), own.unwrap_or(0), None),
            Some(last) => {
                // Where this packet sits: its own decode time, else the
                // end of the packet before it.
                let at = match (given, own) {
                    (Some(v), Some(tick)) => Some((v, tb, tick)),
                    _ => match (last.value, last.duration) {
                        (Some(v), Some(d)) => {
                            let end = v.checked_add(d).ok_or_else(range)?;
                            let lconv = self.conversion(last.tb);
                            Some((end, last.tb, lconv.tick(end)?))
                        }
                        _ => None,
                    },
                };
                let candidate = at.filter(|&(v, vtb, tick)| {
                    let advances = match last.value {
                        Some(lv) if last.tb == vtb => v > lv,
                        _ => tick > last.tick,
                    };
                    advances && tick >= last.tick
                });
                match candidate {
                    Some((v, vtb, tick)) => {
                        let delta = u32::try_from(tick - last.tick).map_err(|_| {
                            Error::invalid(format!(
                                "mp4 muxer: a sample lasts more than 2^32 ticks of the media \
                                 timescale {}; choose a coarser one with \
                                 Mp4MuxerOptions::track_timescales",
                                self.scale
                            ))
                        })?;
                        // Keep the value in this packet's units when the
                        // continuation was computed in the last one's.
                        let value = if vtb == tb { Some(v) } else { None };
                        (value, tick, Some(delta))
                    }
                    None => {
                        let tick = last
                            .tick
                            .checked_add(i64::from(last.provisional))
                            .ok_or_else(range)?;
                        (given, tick, Some(last.provisional))
                    }
                }
            }
        };
        if self.origin.is_none() {
            self.origin = Some(tick);
        }
        if let Some(d) = prev_delta {
            self.settled = Some(d);
        }
        // The nearest tick to the end of this packet, and from it the
        // duration to write if this is the last sample.
        let end = match (duration, value) {
            (Some(d), Some(v)) => Some(conv.tick(v.checked_add(d).ok_or_else(range)?)?),
            _ => None,
        };
        let provisional = match (duration, value, end) {
            (Some(_), Some(v), Some(end)) => {
                let start = match own {
                    Some(t) if given == Some(v) => t,
                    _ => conv.tick(v)?,
                };
                u32::try_from(end - start).unwrap_or(u32::MAX)
            }
            (Some(d), _, _) => u32::try_from(conv.tick(d)?).unwrap_or(u32::MAX),
            (None, _, _) => self.settled.or(self.frame_ticks).unwrap_or(1),
        };
        let pts = match packet.pts {
            Some(p) if Some(p) == given => own,
            Some(p) => Some(conv.tick(p)?),
            None => None,
        };
        let stated_end = match (packet.pts, duration) {
            (Some(p), Some(_)) if Some(p) == value => end,
            (Some(p), Some(d)) => Some(conv.tick(p.checked_add(d).ok_or_else(range)?)?),
            _ => None,
        };
        self.last = Some(Last {
            value,
            tb,
            duration,
            tick,
            provisional,
        });
        Ok(Stamped {
            prev_delta,
            dts: tick,
            pts,
            reorderable: packet.pts.is_some() && packet.dts.is_some(),
            stated_end,
            stated: duration.is_some(),
            provisional,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxideav_core::{CodecId, CodecParameters};

    fn video(tb: TimeBase, rate: Option<Rational>) -> StreamInfo {
        let mut params = CodecParameters::video(CodecId::new("h264"));
        params.frame_rate = rate;
        StreamInfo {
            index: 0,
            time_base: tb,
            duration: None,
            start_time: None,
            params,
        }
    }

    #[test]
    fn timescale_follows_the_stream_clock() {
        for (tb, want) in [
            (TimeBase::new(1, 24), 24),
            (TimeBase::new(1001, 30_000), 30_000),
            (TimeBase::new(1001, 24_000), 24_000),
            (TimeBase::new(1, 1000), 1000),
            (TimeBase::new(1, 90_000), 90_000),
            (TimeBase::new(2, 50), 25),
            (TimeBase::new(1, 1_000_000), 1_000_000),
        ] {
            assert_eq!(media_timescale(&video(tb, None), None), want, "{tb:?}");
        }
        // Too fine or no clock: the frame rate decides, else 90 kHz.
        let ns = TimeBase::new(1, 1_000_000_000);
        assert_eq!(media_timescale(&video(ns, None), None), 90_000);
        let r = |n, d| Some(Rational::new(n, d));
        assert_eq!(media_timescale(&video(ns, r(24, 1)), None), 12_288);
        assert_eq!(media_timescale(&video(ns, r(25, 1)), None), 12_800);
        assert_eq!(media_timescale(&video(ns, r(30_000, 1001)), None), 30_000);
        assert_eq!(media_timescale(&video(ns, r(60_000, 1001)), None), 60_000);
        assert_eq!(media_timescale(&video(ns, r(120, 1)), None), 15_360);
        assert_eq!(
            media_timescale(&video(TimeBase::new(0, 1), r(50, 1)), None),
            12_800
        );
        // The caller's choice wins over everything.
        assert_eq!(
            media_timescale(&video(TimeBase::new(1, 24), None), Some(12_288)),
            12_288
        );
    }

    #[test]
    fn common_timescale_is_a_multiple_of_each() {
        assert_eq!(common_timescale([24]), Some(1008));
        assert_eq!(common_timescale([30_000, 48_000]), Some(240_000));
        assert_eq!(common_timescale([90_000, 44_100]), Some(4_410_000));
        assert_eq!(common_timescale([10_000_000, 44_100]), None);
        assert_eq!(common_timescale([]), None);
    }

    fn packet(tb: TimeBase, pts: Option<i64>, dts: Option<i64>, dur: Option<i64>) -> Packet {
        let mut p = Packet::new(0, tb, Vec::new());
        p.pts = pts;
        p.dts = dts;
        p.duration = dur;
        p
    }

    #[test]
    fn rounding_does_not_accumulate() {
        // 24000/1001 fps stamped in milliseconds, written at 24000:
        // every decode time is the nearest tick to its own timestamp.
        let tb = TimeBase::new(1, 1000);
        let mut clock = TrackClock::new(&video(tb, None), 24_000);
        let mut at = 0i64;
        for k in 0..10_000i64 {
            let ms = (k * 1001 * 1000 + 12_000) / 24_000;
            let s = clock
                .push(&packet(tb, Some(ms), Some(ms), Some(42)))
                .unwrap();
            if let Some(d) = s.prev_delta {
                at += i64::from(d);
            }
            assert_eq!(s.dts, ms * 24);
            assert_eq!(at, s.dts);
        }
    }

    #[test]
    fn durations_come_from_the_next_timestamp() {
        let tb = TimeBase::new(1, 30);
        let mut clock = TrackClock::new(&video(tb, None), 30);
        let times = [0, 1, 3, 4, 9];
        let mut deltas = Vec::new();
        let mut last = 0;
        for t in times {
            let s = clock.push(&packet(tb, Some(t), Some(t), None)).unwrap();
            deltas.extend(s.prev_delta);
            last = s.provisional;
        }
        assert_eq!(deltas, [1, 2, 1, 5]);
        // The last sample repeats the one before it.
        assert_eq!(last, 5);
    }

    #[test]
    fn a_lone_sample_without_a_duration_lasts_one_frame() {
        let tb = TimeBase::new(1, 90_000);
        let stream = video(tb, Some(Rational::new(30_000, 1001)));
        let mut clock = TrackClock::new(&stream, 90_000);
        let s = clock.push(&packet(tb, Some(0), Some(0), None)).unwrap();
        assert_eq!(s.provisional, 3003);
        let mut clock = TrackClock::new(&video(tb, None), 90_000);
        let s = clock.push(&packet(tb, Some(0), Some(0), None)).unwrap();
        assert_eq!(s.provisional, 1);
    }

    #[test]
    fn packets_without_timestamps_continue_exactly() {
        // 1001/30000 s durations on a 1000-tick clock: 33.37 ticks a
        // sample, no drift over the run.
        let tb = TimeBase::new(1001, 30_000);
        let mut clock = TrackClock::new(&video(tb, None), 1000);
        let mut at = 0i64;
        for k in 0..3000i64 {
            let s = clock.push(&packet(tb, None, None, Some(1))).unwrap();
            if let Some(d) = s.prev_delta {
                at += i64::from(d);
            }
            assert_eq!(at, (k * 1001 * 2 + 30).div_euclid(60), "sample {k}");
        }
    }

    #[test]
    fn timestamps_that_stand_still_fall_back_to_durations() {
        let tb = TimeBase::new(1, 48_000);
        let mut clock = TrackClock::new(&video(tb, None), 48_000);
        let mut deltas = Vec::new();
        for _ in 0..4 {
            let s = clock.push(&packet(tb, Some(0), None, Some(1024))).unwrap();
            deltas.extend(s.prev_delta);
        }
        assert_eq!(deltas, [1024, 1024, 1024]);
    }

    #[test]
    fn a_sample_longer_than_the_field_is_refused() {
        let tb = TimeBase::new(1, 1_000_000);
        let mut clock = TrackClock::new(&video(tb, None), 1_000_000);
        clock.push(&packet(tb, Some(0), Some(0), Some(1))).unwrap();
        let far = 5_000_000_000;
        assert!(
            clock
                .push(&packet(tb, Some(far), Some(far), Some(1)))
                .is_err()
        );
    }
}
