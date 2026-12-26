//! The typed picture description of a video track: how its sample grid
//! maps to a display ([`VideoGeometry`]) and what its code values mean
//! ([`ColorSignal`]), from the boxes the sample entry and the track and
//! movie headers carry.

use oxideav_core::geometry::{CleanAperture, DisplayMatrix, VideoGeometry};
use oxideav_core::{
    ColorPrimaries, ColorRange, ColorSignal, MatrixCoefficients, Rational, TransferCharacteristics,
};

use super::{ClapRecord, ColrRecord, Track};

/// The geometry of a video track whose stream reports pictures of
/// `width` × `height`.
///
/// * Pixel aspect ratio: `pasp` (§12.1.4). Without one, a track header
///   whose presentation size has another shape than the picture still
///   states it: the pictures are scaled to that size before the matrix
///   applies (§8.3.2.3).
/// * Clean aperture: `clap` (§12.1.4).
/// * Field order: the QuickTime `fiel` extension.
/// * Display matrix: the track matrix followed by the movie matrix
///   (§6.2.2).
pub(super) fn video_geometry(
    t: &Track,
    movie_matrix: &[i32; 9],
    width: Option<u32>,
    height: Option<u32>,
) -> VideoGeometry {
    let mut g = VideoGeometry::new().with_field_order(t.field_order);
    let size = width.zip(height).filter(|&(w, h)| w > 0 && h > 0);
    g.pixel_aspect = match &t.pasp {
        Some(p) if p.h_spacing > 0 && p.v_spacing > 0 => Some(Rational::new(
            i64::from(p.h_spacing),
            i64::from(p.v_spacing),
        )),
        // (The presentation size of a track with a clean aperture is
        // the aperture's, so it says nothing of the whole picture.)
        _ => size
            .filter(|_| t.clap.is_none())
            .and_then(|(w, h)| {
                VideoGeometry::pixel_aspect_for_display(w, h, t.header.width, t.header.height)
            })
            .filter(|r| r.num != r.den),
    };
    g.clean_aperture = t.clap.as_ref().and_then(|c| {
        let stated = t.width.zip(t.height).filter(|&(w, h)| w > 0 && h > 0);
        clean_aperture(c, stated.or(size)?, size?)
    });
    g.display_matrix = display_matrix(&t.header.matrix, movie_matrix);
    g
}

/// `clap` as the core record. The offsets are from the centre of the
/// picture the sample entry declares (`entry`); the stream may report a
/// smaller one (`output`, the parameter sets' cropping window, which
/// cuts padding rows and columns off the bottom and the right), whose
/// centre lies half the difference up and to the left.
fn clean_aperture(c: &ClapRecord, entry: (u32, u32), output: (u32, u32)) -> Option<CleanAperture> {
    let fraction = |n: i64, d: u32| Rational::new(n, i64::from(d));
    // The numerators of the offsets are signed values in a field the
    // syntax declares unsigned.
    let offset = |n: u32, d: u32, entry: u32, output: u32| {
        let off = fraction(i64::from(n as i32), d);
        // (Entry sizes are 16-bit: nothing below leaves an i64.)
        let cut = i64::from(entry.saturating_sub(output));
        if cut == 0 || d == 0 {
            off
        } else {
            Rational::new(2 * off.num + cut * off.den, 2 * off.den).reduced()
        }
    };
    let clap = CleanAperture::new(
        fraction(i64::from(c.width_n), c.width_d),
        fraction(i64::from(c.height_n), c.height_d),
        offset(c.horiz_off_n, c.horiz_off_d, entry.0, output.0),
        offset(c.vert_off_n, c.vert_off_d, entry.1, output.1),
    );
    clap.is_valid().then_some(clap)
}

/// The track matrix composed with the movie matrix. `None` for the
/// identity, which is what a header with nothing to say stores, and for
/// a matrix that collapses the picture (a header left all zero).
fn display_matrix(track: &[i32; 9], movie: &[i32; 9]) -> Option<DisplayMatrix> {
    let usable = |m: &[i32; 9]| {
        let singular = i64::from(m[0]) * i64::from(m[4]) == i64::from(m[1]) * i64::from(m[3]);
        (!singular && m[8] != 0).then(|| DisplayMatrix::from_fixed(*m))
    };
    let m = match (usable(track), usable(movie)) {
        (Some(t), Some(m)) => t.then(m),
        (Some(m), None) | (None, Some(m)) => m,
        (None, None) => return None,
    };
    (!m.is_identity()).then_some(m)
}

/// The code points a `colr` box states: `nclx` (§12.1.5), or the
/// QuickTime `nclc` form, which has the same three numbers and no range
/// flag. An ICC profile states none.
pub(super) fn color_signal(c: &ColrRecord) -> Option<ColorSignal> {
    let (primaries, transfer, matrix, range) = match c {
        ColrRecord::Nclx {
            colour_primaries,
            transfer_characteristics,
            matrix_coefficients,
            full_range,
        } => (
            *colour_primaries,
            *transfer_characteristics,
            *matrix_coefficients,
            ColorRange::from_full_range_flag(*full_range),
        ),
        ColrRecord::Other {
            colour_type: [b'n', b'c', b'l', b'c'],
            data,
        } => {
            let &[p0, p1, t0, t1, m0, m1] = data.first_chunk::<6>()?;
            (
                u16::from_be_bytes([p0, p1]),
                u16::from_be_bytes([t0, t1]),
                u16::from_be_bytes([m0, m1]),
                ColorRange::Unspecified,
            )
        }
        _ => return None,
    };
    // The code points of ISO/IEC 23091-2 fit eight bits.
    Some(ColorSignal::new(
        range,
        ColorPrimaries(u8::try_from(primaries).ok()?),
        TransferCharacteristics(u8::try_from(transfer).ok()?),
        MatrixCoefficients(u8::try_from(matrix).ok()?),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aperture_follows_the_cropped_picture() {
        // A 1920x1088 sample entry whose aperture shows the top 1080
        // rows, for a stream that reports the 1920x1080 the parameter
        // sets crop to: the same region is then the whole picture.
        let c = ClapRecord {
            width_n: 1920,
            width_d: 1,
            height_n: 1080,
            height_d: 1,
            horiz_off_n: 0,
            horiz_off_d: 1,
            vert_off_n: (-4i32) as u32,
            vert_off_d: 1,
        };
        let whole = |output: (u32, u32)| {
            let clap = clean_aperture(&c, (1920, 1088), output).unwrap();
            clap.rect_in(output.0, output.1).unwrap().to_integer()
        };
        assert_eq!(whole((1920, 1088)), Some((0, 0, 1920, 1080)));
        assert_eq!(whole((1920, 1080)), Some((0, 0, 1920, 1080)));
    }

    #[test]
    fn malformed_apertures_and_extreme_values_are_dropped_not_computed() {
        let mut c = ClapRecord {
            width_n: u32::MAX,
            width_d: u32::MAX,
            height_n: u32::MAX,
            height_d: 1,
            horiz_off_n: i32::MIN as u32,
            horiz_off_d: u32::MAX,
            vert_off_n: 7,
            vert_off_d: u32::MAX,
        };
        assert!(clean_aperture(&c, (65535, 65535), (1, 1)).is_some());
        c.vert_off_d = 0;
        assert_eq!(clean_aperture(&c, (65535, 65535), (1, 1)), None);
        c.vert_off_d = 1;
        c.height_n = 0;
        assert_eq!(clean_aperture(&c, (65535, 65535), (1, 1)), None);
    }

    #[test]
    fn matrices_that_say_nothing_are_unspecified() {
        let identity = DisplayMatrix::IDENTITY.to_fixed();
        let half_turn = [-0x10000, 0, 0, 0, -0x10000, 0, 0, 0, 1 << 30];
        assert_eq!(display_matrix(&identity, &identity), None);
        assert_eq!(display_matrix(&[0; 9], &[0; 9]), None);
        assert_eq!(display_matrix(&[i32::MIN; 9], &identity), None);
        // Two half turns cancel out.
        assert_eq!(display_matrix(&half_turn, &half_turn), None);
        assert_eq!(
            display_matrix(&half_turn, &[0; 9]),
            Some(DisplayMatrix::from_fixed(half_turn))
        );
    }
}
