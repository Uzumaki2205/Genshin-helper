//! Image resizing (`Nearest`, `Linear`, `Area` with OpenCV upscale block-replication, `Cubic`)
//! and `copy_make_border` for `u8` (2D / 3D HWC) and `f32` (2D).

use crate::ops::{BorderMode, CvError, CvResult, Interpolation, map_border_coord};
use ndarray::{Array2, Array3, ArrayView2, ArrayView3};
use std::cell::RefCell;

const MAX_RESIZE_SCRATCH_CAP: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct ResizeScratch {
    horiz: Vec<f64>,
    row_acc: Vec<f64>,
}

impl ResizeScratch {
    fn trim_if_huge(&mut self) {
        if self.horiz.capacity() > MAX_RESIZE_SCRATCH_CAP {
            self.horiz = Vec::new();
        }
        if self.row_acc.capacity() > MAX_RESIZE_SCRATCH_CAP {
            self.row_acc = Vec::new();
        }
    }
}

thread_local! {
    static RESIZE_SCRATCH: RefCell<ResizeScratch> = RefCell::new(ResizeScratch::default());
}

/// Pads a 2D `u8` array using the specified `BorderMode`.
pub fn copy_make_border_u8(
    src: ArrayView2<'_, u8>,
    top: usize,
    bottom: usize,
    left: usize,
    right: usize,
    mode: BorderMode,
) -> CvResult<Array2<u8>> {
    let (h, w) = src.dim();
    if h == 0 || w == 0 {
        return Err(CvError::EmptyInput("copy_make_border_u8 empty input".into()));
    }
    let out_h = h + top + bottom;
    let out_w = w + left + right;
    let const_v = match mode {
        BorderMode::Constant(v) => v.round().clamp(0.0, 255.0) as u8,
        _ => 0,
    };
    let mut out = Array2::<u8>::from_elem((out_h, out_w), const_v);
    let y_map: Vec<Option<usize>> = (0..out_h)
        .map(|y| map_border_coord(y as isize - top as isize, h, mode))
        .collect();
    if left == 0 && right == 0
        && let (Some(src_s), Some(out_s)) = (src.as_slice(), out.as_slice_mut())
    {
        for (dy, &sy_opt) in y_map.iter().enumerate() {
            if let Some(sy) = sy_opt {
                out_s[dy * out_w..(dy + 1) * out_w].copy_from_slice(&src_s[sy * w..(sy + 1) * w]);
            }
        }
        return Ok(out);
    }
    let x_map: Vec<Option<usize>> = (0..out_w)
        .map(|x| map_border_coord(x as isize - left as isize, w, mode))
        .collect();
    for (dy, &sy_opt) in y_map.iter().enumerate() {
        if let Some(sy) = sy_opt {
            for (dx, &sx_opt) in x_map.iter().enumerate() {
                if let Some(sx) = sx_opt {
                    out[[dy, dx]] = src[[sy, sx]];
                }
            }
        }
    }
    Ok(out)
}

/// Pads a 3D `(H, W, C)` `u8` array using the specified `BorderMode`.
pub fn copy_make_border_u8_hwc(
    src: ArrayView3<'_, u8>,
    top: usize,
    bottom: usize,
    left: usize,
    right: usize,
    mode: BorderMode,
) -> CvResult<Array3<u8>> {
    let (h, w, c) = src.dim();
    if h == 0 || w == 0 || c == 0 {
        return Err(CvError::EmptyInput("copy_make_border_u8_hwc empty input".into()));
    }
    let out_h = h + top + bottom;
    let out_w = w + left + right;
    let const_v = match mode {
        BorderMode::Constant(v) => v.round().clamp(0.0, 255.0) as u8,
        _ => 0,
    };
    let mut out = Array3::<u8>::from_elem((out_h, out_w, c), const_v);
    let y_map: Vec<Option<usize>> = (0..out_h)
        .map(|y| map_border_coord(y as isize - top as isize, h, mode))
        .collect();
    let x_map: Vec<Option<usize>> = (0..out_w)
        .map(|x| map_border_coord(x as isize - left as isize, w, mode))
        .collect();
    for (dy, &sy_opt) in y_map.iter().enumerate() {
        if let Some(sy) = sy_opt {
            for (dx, &sx_opt) in x_map.iter().enumerate() {
                if let Some(sx) = sx_opt {
                    for ch in 0..c {
                        out[[dy, dx, ch]] = src[[sy, sx, ch]];
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Pads a 2D `f32` array using the specified `BorderMode`.
pub fn copy_make_border_f32(
    src: ArrayView2<'_, f32>,
    top: usize,
    bottom: usize,
    left: usize,
    right: usize,
    mode: BorderMode,
) -> CvResult<Array2<f32>> {
    let (h, w) = src.dim();
    if h == 0 || w == 0 {
        return Err(CvError::EmptyInput("copy_make_border_f32 empty input".into()));
    }
    let out_h = h + top + bottom;
    let out_w = w + left + right;
    let const_v = match mode {
        BorderMode::Constant(v) => v,
        _ => 0.0,
    };
    let mut out = Array2::<f32>::from_elem((out_h, out_w), const_v);
    let y_map: Vec<Option<usize>> = (0..out_h)
        .map(|y| map_border_coord(y as isize - top as isize, h, mode))
        .collect();
    if left == 0 && right == 0
        && let (Some(src_s), Some(out_s)) = (src.as_slice(), out.as_slice_mut())
    {
        for (dy, &sy_opt) in y_map.iter().enumerate() {
            if let Some(sy) = sy_opt {
                out_s[dy * out_w..(dy + 1) * out_w].copy_from_slice(&src_s[sy * w..(sy + 1) * w]);
            }
        }
        return Ok(out);
    }
    let x_map: Vec<Option<usize>> = (0..out_w)
        .map(|x| map_border_coord(x as isize - left as isize, w, mode))
        .collect();
    for (dy, &sy_opt) in y_map.iter().enumerate() {
        if let Some(sy) = sy_opt {
            for (dx, &sx_opt) in x_map.iter().enumerate() {
                if let Some(sx) = sx_opt {
                    out[[dy, dx]] = src[[sy, sx]];
                }
            }
        }
    }
    Ok(out)
}

#[inline]
fn cubic_weights(t: f64) -> [f64; 4] {
    const A: f64 = -0.75;
    let w0 = ((A * (t + 1.0) - 5.0 * A) * (t + 1.0) + 8.0 * A) * (t + 1.0) - 4.0 * A;
    let w1 = ((A + 2.0) * t - (A + 3.0)) * t * t + 1.0;
    let s = 1.0 - t;
    let w2 = ((A + 2.0) * s - (A + 3.0)) * s * s + 1.0;
    let w3 = 1.0 - w0 - w1 - w2;
    [w0, w1, w2, w3]
}

struct AxisTaps {
    // CSR-packed variable-length spans per destination coordinate
    offsets: Vec<usize>,
    taps: Vec<(usize, f64)>,
}

impl AxisTaps {
    #[inline]
    fn span(&self, idx: usize) -> &[(usize, f64)] {
        &self.taps[self.offsets[idx]..self.offsets[idx + 1]]
    }
}

fn build_axis_taps(src_len: usize, dst_len: usize, interp: Interpolation) -> AxisTaps {
    let mut offsets = Vec::with_capacity(dst_len + 1);
    offsets.push(0);
    let cap = match interp {
        Interpolation::Nearest => dst_len,
        Interpolation::Linear => dst_len * 2,
        Interpolation::Area => {
            if dst_len >= src_len {
                dst_len * 2
            } else {
                dst_len * ((src_len / dst_len) + 3)
            }
        }
        Interpolation::Cubic => dst_len * 4,
    };
    let mut taps = Vec::with_capacity(cap);
    match interp {
        Interpolation::Nearest => {
            let scale = src_len as f64 / dst_len as f64;
            for dx in 0..dst_len {
                let sx = ((dx as f64) * scale).floor() as usize;
                taps.push((sx.min(src_len - 1), 1.0));
                offsets.push(taps.len());
            }
        }
        Interpolation::Linear => {
            let scale = src_len as f64 / dst_len as f64;
            for dx in 0..dst_len {
                let fx = (dx as f64 + 0.5) * scale - 0.5;
                let ix = fx.floor() as isize;
                let alpha = fx - ix as f64;
                let x0 = ix.clamp(0, src_len as isize - 1) as usize;
                let x1 = (ix + 1).clamp(0, src_len as isize - 1) as usize;
                if x0 == x1 {
                    taps.push((x0, 1.0));
                } else {
                    taps.push((x0, 1.0 - alpha));
                    taps.push((x1, alpha));
                }
                offsets.push(taps.len());
            }
        }
        Interpolation::Area => {
            if dst_len >= src_len {
                // OpenCV INTER_AREA upscale: block replication on integer multiples,
                // weighted boundary interpolation otherwise.
                let inv_scale = src_len as f64 / dst_len as f64;
                let scale = dst_len as f64 / src_len as f64;
                for dx in 0..dst_len {
                    let sx = ((dx as f64) * inv_scale).floor() as usize;
                    let sx_c = sx.min(src_len - 1);
                    let alpha = ((dx + 1) as f64 - (sx + 1) as f64 * scale).clamp(0.0, 1.0);
                    if alpha <= 0.0 || sx_c + 1 >= src_len {
                        taps.push((sx_c, 1.0));
                    } else {
                        taps.push((sx_c, 1.0 - alpha));
                        taps.push((sx_c + 1, alpha));
                    }
                    offsets.push(taps.len());
                }
            } else {
                // Exact fractional box area overlap
                let scale = src_len as f64 / dst_len as f64;
                for dx in 0..dst_len {
                    let fx0 = dx as f64 * scale;
                    let fx1 = (dx + 1) as f64 * scale;
                    let sx0 = fx0.floor() as usize;
                    let sx1 = (fx1.ceil() as usize).min(src_len);
                    let start = taps.len();
                    let mut w_sum = 0.0f64;
                    for sx in sx0..sx1 {
                        let overlap = (fx1.min((sx + 1) as f64) - fx0.max(sx as f64)).max(0.0);
                        if overlap > 0.0 {
                            taps.push((sx, overlap));
                            w_sum += overlap;
                        }
                    }
                    if w_sum > 0.0 {
                        let inv = 1.0 / w_sum;
                        for (_, w) in &mut taps[start..] {
                            *w *= inv;
                        }
                    } else {
                        taps.push((sx0.min(src_len - 1), 1.0));
                    }
                    offsets.push(taps.len());
                }
            }
        }
        Interpolation::Cubic => {
            let scale = src_len as f64 / dst_len as f64;
            let last = src_len as isize - 1;
            for dx in 0..dst_len {
                let fx = (dx as f64 + 0.5) * scale - 0.5;
                let ix = fx.floor() as isize;
                let t = fx - ix as f64;
                let w = cubic_weights(t);
                taps.push(((ix - 1).clamp(0, last) as usize, w[0]));
                taps.push((ix.clamp(0, last) as usize, w[1]));
                taps.push(((ix + 1).clamp(0, last) as usize, w[2]));
                taps.push(((ix + 2).clamp(0, last) as usize, w[3]));
                offsets.push(taps.len());
            }
        }
    }
    AxisTaps { offsets, taps }
}

/// Bit-exact 2x `Interpolation::Area` 2D downscaler (`(a+b+c+d+2)>>2 == ((a+b+c+d)*0.25).round()`).
fn resize_u8_2x_area(src: ArrayView2<'_, u8>) -> Array2<u8> {
    let (_, src_w) = src.dim();
    let dst_w = src_w / 2;
    let dst_h = src.dim().0 / 2;
    let mut out = Array2::<u8>::zeros((dst_h, dst_w));
    let out_s = out.as_slice_mut().expect("contiguous output");
    for dy in 0..dst_h {
        let r0 = src.row(2 * dy);
        let r1 = src.row(2 * dy + 1);
        let dst_row = &mut out_s[dy * dst_w..(dy + 1) * dst_w];
        if let (Some(s0), Some(s1)) = (r0.as_slice(), r1.as_slice()) {
            for (dx, dst) in dst_row.iter_mut().enumerate() {
                let i = dx * 2;
                let sum = s0[i] as u32 + s0[i + 1] as u32 + s1[i] as u32 + s1[i + 1] as u32;
                *dst = ((sum + 2) >> 2) as u8;
            }
        } else {
            for (dx, dst) in dst_row.iter_mut().enumerate() {
                let i = dx * 2;
                let sum = r0[i] as u32 + r0[i + 1] as u32 + r1[i] as u32 + r1[i + 1] as u32;
                *dst = ((sum + 2) >> 2) as u8;
            }
        }
    }
    out
}

/// Bit-exact 2x `Interpolation::Area` HWC downscaler.
fn resize_u8_hwc_2x_area(src: ArrayView3<'_, u8>) -> Array3<u8> {
    let (src_h, src_w, c) = src.dim();
    let dst_w = src_w / 2;
    let dst_h = src_h / 2;
    let mut out = Array3::<u8>::zeros((dst_h, dst_w, c));
    let out_s = out.as_slice_mut().expect("contiguous output");
    let row_elems = dst_w * c;
    for dy in 0..dst_h {
        let r0 = src.index_axis(ndarray::Axis(0), 2 * dy);
        let r1 = src.index_axis(ndarray::Axis(0), 2 * dy + 1);
        let dst_row = &mut out_s[dy * row_elems..(dy + 1) * row_elems];
        if c == 3
            && let (Some(s0), Some(s1)) = (r0.as_slice(), r1.as_slice())
        {
            for dx in 0..dst_w {
                let i = dx * 6;
                let o = dx * 3;
                dst_row[o] = ((s0[i] as u32
                    + s0[i + 3] as u32
                    + s1[i] as u32
                    + s1[i + 3] as u32
                    + 2)
                    >> 2) as u8;
                dst_row[o + 1] = ((s0[i + 1] as u32
                    + s0[i + 4] as u32
                    + s1[i + 1] as u32
                    + s1[i + 4] as u32
                    + 2)
                    >> 2) as u8;
                dst_row[o + 2] = ((s0[i + 2] as u32
                    + s0[i + 5] as u32
                    + s1[i + 2] as u32
                    + s1[i + 5] as u32
                    + 2)
                    >> 2) as u8;
            }
        } else {
            for dx in 0..dst_w {
                let sx = dx * 2;
                let o = dx * c;
                for ch in 0..c {
                    let sum = r0[[sx, ch]] as u32
                        + r0[[sx + 1, ch]] as u32
                        + r1[[sx, ch]] as u32
                        + r1[[sx + 1, ch]] as u32;
                    dst_row[o + ch] = ((sum + 2) >> 2) as u8;
                }
            }
        }
    }
    out
}

/// Resizes a 2D `u8` grayscale image to `(dst_w, dst_h)`.
pub fn resize_u8(
    src: ArrayView2<'_, u8>,
    dst_w: usize,
    dst_h: usize,
    interp: Interpolation,
) -> CvResult<Array2<u8>> {
    let (src_h, src_w) = src.dim();
    if src_h == 0 || src_w == 0 || dst_w == 0 || dst_h == 0 {
        return Err(CvError::EmptyInput("resize_u8 zero dimension".into()));
    }
    if src_w == dst_w && src_h == dst_h {
        return Ok(src.to_owned());
    }
    if dst_w * 2 == src_w && dst_h * 2 == src_h && matches!(interp, Interpolation::Area) {
        return Ok(resize_u8_2x_area(src));
    }
    let xtaps = build_axis_taps(src_w, dst_w, interp);
    let ytaps = build_axis_taps(src_h, dst_h, interp);

    if matches!(interp, Interpolation::Nearest) {
        let mut out = Array2::<u8>::zeros((dst_h, dst_w));
        let out_s = out.as_slice_mut().expect("contiguous");
        for dy in 0..dst_h {
            let sy = ytaps.span(dy)[0].0;
            let row_view = src.row(sy);
            let dst_row = &mut out_s[dy * dst_w..(dy + 1) * dst_w];
            if let Some(s) = row_view.as_slice() {
                for (dx, dst) in dst_row.iter_mut().enumerate() {
                    *dst = s[xtaps.span(dx)[0].0];
                }
            } else {
                for (dx, dst) in dst_row.iter_mut().enumerate() {
                    *dst = row_view[xtaps.span(dx)[0].0];
                }
            }
        }
        return Ok(out);
    }

    let mut out = Array2::<u8>::zeros((dst_h, dst_w));
    let out_s = out.as_slice_mut().expect("contiguous");
    RESIZE_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        let horiz_len = src_h * dst_w;
        if sc.horiz.len() < horiz_len {
            sc.horiz.resize(horiz_len, 0.0);
        }
        if sc.row_acc.len() < dst_w {
            sc.row_acc.resize(dst_w, 0.0);
        }
        let ResizeScratch { horiz, row_acc } = &mut *sc;
        let horiz = &mut horiz[..horiz_len];
        let row_acc = &mut row_acc[..dst_w];

        for sy in 0..src_h {
            let hrow = &mut horiz[sy * dst_w..(sy + 1) * dst_w];
            let row_view = src.row(sy);
            if let Some(s) = row_view.as_slice() {
                for (dx, dst) in hrow.iter_mut().enumerate() {
                    let mut acc = 0.0f64;
                    for &(sx, w) in xtaps.span(dx) {
                        acc += s[sx] as f64 * w;
                    }
                    *dst = acc;
                }
            } else {
                for (dx, dst) in hrow.iter_mut().enumerate() {
                    let mut acc = 0.0f64;
                    for &(sx, w) in xtaps.span(dx) {
                        acc += row_view[sx] as f64 * w;
                    }
                    *dst = acc;
                }
            }
        }

        for dy in 0..dst_h {
            let yspan = ytaps.span(dy);
            let dst_row = &mut out_s[dy * dst_w..(dy + 1) * dst_w];
            match *yspan {
                [(sy0, w0)] => {
                    let h0 = &horiz[sy0 * dst_w..(sy0 + 1) * dst_w];
                    for (d, &v) in dst_row.iter_mut().zip(h0.iter()) {
                        *d = (v * w0).round().clamp(0.0, 255.0) as u8;
                    }
                }
                [(sy0, w0), (sy1, w1)] => {
                    let h0 = &horiz[sy0 * dst_w..(sy0 + 1) * dst_w];
                    let h1 = &horiz[sy1 * dst_w..(sy1 + 1) * dst_w];
                    for ((d, &v0), &v1) in dst_row.iter_mut().zip(h0.iter()).zip(h1.iter()) {
                        let acc = (0.0f64 + v0 * w0) + v1 * w1;
                        *d = acc.round().clamp(0.0, 255.0) as u8;
                    }
                }
                _ => {
                    row_acc.fill(0.0);
                    for &(sy, w) in yspan {
                        let hrow = &horiz[sy * dst_w..(sy + 1) * dst_w];
                        for (a, &v) in row_acc.iter_mut().zip(hrow.iter()) {
                            *a += v * w;
                        }
                    }
                    for (d, &a) in dst_row.iter_mut().zip(row_acc.iter()) {
                        *d = a.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
        sc.trim_if_huge();
    });
    Ok(out)
}

/// Resizes a 3D `(H, W, C)` `u8` image to `(dst_w, dst_h)`.
pub fn resize_u8_hwc(
    src: ArrayView3<'_, u8>,
    dst_w: usize,
    dst_h: usize,
    interp: Interpolation,
) -> CvResult<Array3<u8>> {
    let (src_h, src_w, c) = src.dim();
    if src_h == 0 || src_w == 0 || c == 0 || dst_w == 0 || dst_h == 0 {
        return Err(CvError::EmptyInput("resize_u8_hwc zero dimension".into()));
    }
    if src_w == dst_w && src_h == dst_h {
        return Ok(src.to_owned());
    }
    if dst_w == src_w * 2 && dst_h == src_h * 2 && matches!(interp, Interpolation::Linear) {
        return Ok(resize_u8_hwc_2x_linear(src));
    }
    if dst_w * 2 == src_w && dst_h * 2 == src_h && matches!(interp, Interpolation::Area) {
        return Ok(resize_u8_hwc_2x_area(src));
    }
    let xtaps = build_axis_taps(src_w, dst_w, interp);
    let ytaps = build_axis_taps(src_h, dst_h, interp);

    if matches!(interp, Interpolation::Nearest) {
        let mut out = Array3::<u8>::zeros((dst_h, dst_w, c));
        let out_s = out.as_slice_mut().expect("contiguous");
        let row_elems = dst_w * c;
        for dy in 0..dst_h {
            let sy = ytaps.span(dy)[0].0;
            let row_view = src.index_axis(ndarray::Axis(0), sy);
            let dst_row = &mut out_s[dy * row_elems..(dy + 1) * row_elems];
            for dx in 0..dst_w {
                let sx = xtaps.span(dx)[0].0;
                for ch in 0..c {
                    dst_row[dx * c + ch] = row_view[[sx, ch]];
                }
            }
        }
        return Ok(out);
    }

    let mut out = Array3::<u8>::zeros((dst_h, dst_w, c));
    let out_s = out.as_slice_mut().expect("contiguous");
    let row_elems = dst_w * c;
    RESIZE_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        let horiz_len = src_h * row_elems;
        if sc.horiz.len() < horiz_len {
            sc.horiz.resize(horiz_len, 0.0);
        }
        if sc.row_acc.len() < row_elems {
            sc.row_acc.resize(row_elems, 0.0);
        }
        let ResizeScratch { horiz, row_acc } = &mut *sc;
        let horiz = &mut horiz[..horiz_len];
        let row_acc = &mut row_acc[..row_elems];

        for sy in 0..src_h {
            let hrow = &mut horiz[sy * row_elems..(sy + 1) * row_elems];
            let row_view = src.index_axis(ndarray::Axis(0), sy);
            if c == 3 {
                if let Some(rs) = row_view.as_slice() {
                    for dx in 0..dst_w {
                        let mut a0 = 0.0f64;
                        let mut a1 = 0.0f64;
                        let mut a2 = 0.0f64;
                        for &(sx, w) in xtaps.span(dx) {
                            let p = sx * 3;
                            a0 += rs[p] as f64 * w;
                            a1 += rs[p + 1] as f64 * w;
                            a2 += rs[p + 2] as f64 * w;
                        }
                        let o = dx * 3;
                        hrow[o] = a0;
                        hrow[o + 1] = a1;
                        hrow[o + 2] = a2;
                    }
                } else {
                    for dx in 0..dst_w {
                        let mut a0 = 0.0f64;
                        let mut a1 = 0.0f64;
                        let mut a2 = 0.0f64;
                        for &(sx, w) in xtaps.span(dx) {
                            a0 += row_view[[sx, 0]] as f64 * w;
                            a1 += row_view[[sx, 1]] as f64 * w;
                            a2 += row_view[[sx, 2]] as f64 * w;
                        }
                        let o = dx * 3;
                        hrow[o] = a0;
                        hrow[o + 1] = a1;
                        hrow[o + 2] = a2;
                    }
                }
            } else if c <= 4 {
                for dx in 0..dst_w {
                    let mut acc = [0.0f64; 4];
                    for &(sx, w) in xtaps.span(dx) {
                        for ch in 0..c {
                            acc[ch] += row_view[[sx, ch]] as f64 * w;
                        }
                    }
                    let o = dx * c;
                    hrow[o..o + c].copy_from_slice(&acc[..c]);
                }
            } else {
                hrow.fill(0.0);
                for dx in 0..dst_w {
                    let o = dx * c;
                    for &(sx, w) in xtaps.span(dx) {
                        for ch in 0..c {
                            hrow[o + ch] += row_view[[sx, ch]] as f64 * w;
                        }
                    }
                }
            }
        }

        for dy in 0..dst_h {
            let yspan = ytaps.span(dy);
            let dst_row = &mut out_s[dy * row_elems..(dy + 1) * row_elems];
            match *yspan {
                [(sy0, w0)] => {
                    let h0 = &horiz[sy0 * row_elems..(sy0 + 1) * row_elems];
                    for (d, &v) in dst_row.iter_mut().zip(h0.iter()) {
                        *d = (v * w0).round().clamp(0.0, 255.0) as u8;
                    }
                }
                [(sy0, w0), (sy1, w1)] => {
                    let h0 = &horiz[sy0 * row_elems..(sy0 + 1) * row_elems];
                    let h1 = &horiz[sy1 * row_elems..(sy1 + 1) * row_elems];
                    for ((d, &v0), &v1) in dst_row.iter_mut().zip(h0.iter()).zip(h1.iter()) {
                        let acc = (0.0f64 + v0 * w0) + v1 * w1;
                        *d = acc.round().clamp(0.0, 255.0) as u8;
                    }
                }
                _ => {
                    row_acc.fill(0.0);
                    for &(sy, w) in yspan {
                        let hrow = &horiz[sy * row_elems..(sy + 1) * row_elems];
                        for (a, &v) in row_acc.iter_mut().zip(hrow.iter()) {
                            *a += v * w;
                        }
                    }
                    for (d, &a) in dst_row.iter_mut().zip(row_acc.iter()) {
                        *d = a.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
        sc.trim_if_huge();
    });
    Ok(out)
}

/// Resizes a 2D `f32` image to `(dst_w, dst_h)`.
pub fn resize_f32(
    src: ArrayView2<'_, f32>,
    dst_w: usize,
    dst_h: usize,
    interp: Interpolation,
) -> CvResult<Array2<f32>> {
    let (src_h, src_w) = src.dim();
    if src_h == 0 || src_w == 0 || dst_w == 0 || dst_h == 0 {
        return Err(CvError::EmptyInput("resize_f32 zero dimension".into()));
    }
    if src_w == dst_w && src_h == dst_h {
        return Ok(src.to_owned());
    }
    if dst_w == src_w * 2 && dst_h == src_h * 2 && matches!(interp, Interpolation::Linear) {
        return Ok(resize_f32_2x_linear(src));
    }
    let xtaps = build_axis_taps(src_w, dst_w, interp);
    let ytaps = build_axis_taps(src_h, dst_h, interp);

    let mut out = Array2::<f32>::zeros((dst_h, dst_w));
    let out_s = out.as_slice_mut().expect("contiguous");
    RESIZE_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        let horiz_len = src_h * dst_w;
        if sc.horiz.len() < horiz_len {
            sc.horiz.resize(horiz_len, 0.0);
        }
        if sc.row_acc.len() < dst_w {
            sc.row_acc.resize(dst_w, 0.0);
        }
        let ResizeScratch { horiz, row_acc } = &mut *sc;
        let horiz = &mut horiz[..horiz_len];
        let row_acc = &mut row_acc[..dst_w];

        for sy in 0..src_h {
            let hrow = &mut horiz[sy * dst_w..(sy + 1) * dst_w];
            let row_view = src.row(sy);
            if let Some(s) = row_view.as_slice() {
                for (dx, dst) in hrow.iter_mut().enumerate() {
                    let mut acc = 0.0f64;
                    for &(sx, w) in xtaps.span(dx) {
                        acc += s[sx] as f64 * w;
                    }
                    *dst = acc;
                }
            } else {
                for (dx, dst) in hrow.iter_mut().enumerate() {
                    let mut acc = 0.0f64;
                    for &(sx, w) in xtaps.span(dx) {
                        acc += row_view[sx] as f64 * w;
                    }
                    *dst = acc;
                }
            }
        }

        for dy in 0..dst_h {
            let yspan = ytaps.span(dy);
            let dst_row = &mut out_s[dy * dst_w..(dy + 1) * dst_w];
            match *yspan {
                [(sy0, w0)] => {
                    let h0 = &horiz[sy0 * dst_w..(sy0 + 1) * dst_w];
                    for (d, &v) in dst_row.iter_mut().zip(h0.iter()) {
                        *d = (0.0f64 + v * w0) as f32;
                    }
                }
                [(sy0, w0), (sy1, w1)] => {
                    let h0 = &horiz[sy0 * dst_w..(sy0 + 1) * dst_w];
                    let h1 = &horiz[sy1 * dst_w..(sy1 + 1) * dst_w];
                    for ((d, &v0), &v1) in dst_row.iter_mut().zip(h0.iter()).zip(h1.iter()) {
                        *d = ((0.0f64 + v0 * w0) + v1 * w1) as f32;
                    }
                }
                _ => {
                    row_acc.fill(0.0);
                    for &(sy, w) in yspan {
                        let hrow = &horiz[sy * dst_w..(sy + 1) * dst_w];
                        for (a, &v) in row_acc.iter_mut().zip(hrow.iter()) {
                            *a += v * w;
                        }
                    }
                    for (d, &a) in dst_row.iter_mut().zip(row_acc.iter()) {
                        *d = a as f32;
                    }
                }
            }
        }
        sc.trim_if_huge();
    });
    Ok(out)
}

/// Computes horizontal 2x linear weights multiplied by 4 (`3*a + b`) for one HWC row.
#[inline]
fn fill_horiz_2x_linear_u16(src: ArrayView3<'_, u8>, sy: usize, dst: &mut [u16]) {
    let (_, src_w, c) = src.dim();
    let row = src.index_axis(ndarray::Axis(0), sy);
    if c == 3 {
        if let Some(s) = row.as_slice() {
            dst[0] = s[0] as u16 * 4;
            dst[1] = s[1] as u16 * 4;
            dst[2] = s[2] as u16 * 4;
            for sx in 0..(src_w - 1) {
                let a = &s[sx * 3..sx * 3 + 3];
                let b = &s[(sx + 1) * 3..(sx + 1) * 3 + 3];
                let o1 = (2 * sx + 1) * 3;
                let o2 = o1 + 3;
                for ch in 0..3 {
                    let va = a[ch] as u16;
                    let vb = b[ch] as u16;
                    dst[o1 + ch] = 3 * va + vb;
                    dst[o2 + ch] = va + 3 * vb;
                }
            }
            let plast = &s[(src_w - 1) * 3..(src_w - 1) * 3 + 3];
            let olast = (2 * src_w - 1) * 3;
            dst[olast] = plast[0] as u16 * 4;
            dst[olast + 1] = plast[1] as u16 * 4;
            dst[olast + 2] = plast[2] as u16 * 4;
            return;
        }
        // Safe strided 3-channel path (e.g. sliced from a 4-channel BGRA image).
        dst[0] = row[[0, 0]] as u16 * 4;
        dst[1] = row[[0, 1]] as u16 * 4;
        dst[2] = row[[0, 2]] as u16 * 4;
        for sx in 0..(src_w - 1) {
            let o1 = (2 * sx + 1) * 3;
            let o2 = o1 + 3;
            for ch in 0..3 {
                let va = row[[sx, ch]] as u16;
                let vb = row[[sx + 1, ch]] as u16;
                dst[o1 + ch] = 3 * va + vb;
                dst[o2 + ch] = va + 3 * vb;
            }
        }
        let olast = (2 * src_w - 1) * 3;
        dst[olast] = row[[src_w - 1, 0]] as u16 * 4;
        dst[olast + 1] = row[[src_w - 1, 1]] as u16 * 4;
        dst[olast + 2] = row[[src_w - 1, 2]] as u16 * 4;
        return;
    }

    for ch in 0..c {
        dst[ch] = row[[0, ch]] as u16 * 4;
    }
    for sx in 0..(src_w - 1) {
        let o1 = (2 * sx + 1) * c;
        let o2 = (2 * sx + 2) * c;
        for ch in 0..c {
            let va = row[[sx, ch]] as u16;
            let vb = row[[sx + 1, ch]] as u16;
            dst[o1 + ch] = 3 * va + vb;
            dst[o2 + ch] = va + 3 * vb;
        }
    }
    let olast = (2 * src_w - 1) * c;
    for ch in 0..c {
        dst[olast + ch] = row[[src_w - 1, ch]] as u16 * 4;
    }
}

/// Bit-exact 2x `Interpolation::Linear` HWC upscaler matching `build_axis_taps(Linear)`.
/// Dyadic 0.75/0.25 weights in f64 have zero rounding error, so `((9*a+3*b+3*c+d+8)>>4)`
/// matches `(f64::round)` for all u8 inputs while eliminating heap tap tables.
fn resize_u8_hwc_2x_linear(src: ArrayView3<'_, u8>) -> Array3<u8> {
    let (src_h, src_w, c) = src.dim();
    let dst_w = src_w * 2;
    let dst_h = src_h * 2;
    let row_elems = dst_w * c;
    let mut out = Array3::<u8>::zeros((dst_h, dst_w, c));
    let out_s = out.as_slice_mut().expect("contiguous output");

    let mut h_prev = vec![0u16; row_elems];
    let mut h_curr = vec![0u16; row_elems];
    fill_horiz_2x_linear_u16(src, 0, &mut h_prev);

    // dy = 0: vertical tap is [(0, 1.0)] == 4 * h0 / 4.
    let dst_r0 = &mut out_s[0..row_elems];
    for (d, &hv) in dst_r0.iter_mut().zip(h_prev.iter()) {
        *d = ((hv as u32 + 2) >> 2) as u8;
    }

    for sy in 0..(src_h - 1) {
        fill_horiz_2x_linear_u16(src, sy + 1, &mut h_curr);
        let dy1 = 2 * sy + 1;
        let dy2 = dy1 + 1;
        let out1 = &mut out_s[dy1 * row_elems..(dy1 + 1) * row_elems];
        for ((d, &a), &b) in out1.iter_mut().zip(h_prev.iter()).zip(h_curr.iter()) {
            *d = ((3 * a as u32 + b as u32 + 8) >> 4) as u8;
        }
        let out2 = &mut out_s[dy2 * row_elems..(dy2 + 1) * row_elems];
        for ((d, &a), &b) in out2.iter_mut().zip(h_prev.iter()).zip(h_curr.iter()) {
            *d = ((a as u32 + 3 * b as u32 + 8) >> 4) as u8;
        }
        std::mem::swap(&mut h_prev, &mut h_curr);
    }

    // dy = dst_h - 1: vertical tap is [(src_h - 1, 1.0)].
    let dst_rlast = &mut out_s[(dst_h - 1) * row_elems..dst_h * row_elems];
    for (d, &hv) in dst_rlast.iter_mut().zip(h_prev.iter()) {
        *d = ((hv as u32 + 2) >> 2) as u8;
    }
    out
}

#[inline]
fn fill_horiz_2x_linear_f64(src: ArrayView2<'_, f32>, sy: usize, dst: &mut [f64]) {
    let (_, src_w) = src.dim();
    let row = src.row(sy);
    if let Some(s) = row.as_slice() {
        dst[0] = s[0] as f64;
        for sx in 0..(src_w - 1) {
            let a = s[sx] as f64;
            let b = s[sx + 1] as f64;
            dst[2 * sx + 1] = a * 0.75 + b * 0.25;
            dst[2 * sx + 2] = a * 0.25 + b * 0.75;
        }
        dst[2 * src_w - 1] = s[src_w - 1] as f64;
    } else {
        dst[0] = row[0] as f64;
        for sx in 0..(src_w - 1) {
            let a = row[sx] as f64;
            let b = row[sx + 1] as f64;
            dst[2 * sx + 1] = a * 0.75 + b * 0.25;
            dst[2 * sx + 2] = a * 0.25 + b * 0.75;
        }
        dst[2 * src_w - 1] = row[src_w - 1] as f64;
    }
}

fn resize_f32_2x_linear(src: ArrayView2<'_, f32>) -> Array2<f32> {
    let (src_h, src_w) = src.dim();
    let dst_w = src_w * 2;
    let dst_h = src_h * 2;
    let mut out = Array2::<f32>::zeros((dst_h, dst_w));
    let out_s = out.as_slice_mut().expect("contiguous output");

    let mut h_prev = vec![0.0f64; dst_w];
    let mut h_curr = vec![0.0f64; dst_w];
    fill_horiz_2x_linear_f64(src, 0, &mut h_prev);

    let r0 = &mut out_s[0..dst_w];
    for (d, &hv) in r0.iter_mut().zip(h_prev.iter()) {
        *d = hv as f32;
    }

    for sy in 0..(src_h - 1) {
        fill_horiz_2x_linear_f64(src, sy + 1, &mut h_curr);
        let dy1 = 2 * sy + 1;
        let dy2 = dy1 + 1;
        let out1 = &mut out_s[dy1 * dst_w..(dy1 + 1) * dst_w];
        for ((d, &a), &b) in out1.iter_mut().zip(h_prev.iter()).zip(h_curr.iter()) {
            *d = (a * 0.75 + b * 0.25) as f32;
        }
        let out2 = &mut out_s[dy2 * dst_w..(dy2 + 1) * dst_w];
        for ((d, &a), &b) in out2.iter_mut().zip(h_prev.iter()).zip(h_curr.iter()) {
            *d = (a * 0.25 + b * 0.75) as f32;
        }
        std::mem::swap(&mut h_prev, &mut h_curr);
    }

    let rlast = &mut out_s[(dst_h - 1) * dst_w..dst_h * dst_w];
    for (d, &hv) in rlast.iter_mut().zip(h_prev.iter()) {
        *d = hv as f32;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::{array, s};

    #[test]
    fn inter_area_upscale_matches_opencv_block_and_fractional() {
        let a = array![[10u8, 20, 30], [40, 50, 60]];
        let up2 = resize_u8(a.view(), 6, 4, Interpolation::Area).unwrap();
        assert_eq!(
            up2,
            array![
                [10, 10, 20, 20, 30, 30],
                [10, 10, 20, 20, 30, 30],
                [40, 40, 50, 50, 60, 60],
                [40, 40, 50, 50, 60, 60]
            ]
        );
        let up_frac = resize_u8(a.view(), 7, 5, Interpolation::Area).unwrap();
        assert_eq!(up_frac.row(0).to_vec(), vec![10, 10, 17, 20, 23, 30, 30]);
        assert_eq!(up_frac.row(2).to_vec(), vec![25, 25, 32, 35, 38, 45, 45]);
    }

    #[test]
    fn inter_area_downscale_averages_blocks() {
        let a = array![
            [10u8, 20, 30, 40],
            [10, 20, 30, 40],
            [50, 60, 70, 80],
            [50, 60, 70, 80]
        ];
        let down = resize_u8(a.view(), 2, 2, Interpolation::Area).unwrap();
        assert_eq!(down, array![[15, 35], [55, 75]]);
    }

    #[test]
    fn copy_make_border_wrap_y() {
        let a = array![[1u8, 2], [3, 4], [5, 6]];
        let padded = copy_make_border_u8(a.view(), 2, 2, 0, 0, BorderMode::Wrap).unwrap();
        assert_eq!(padded.row(0).to_vec(), vec![3, 4]);
        assert_eq!(padded.row(1).to_vec(), vec![5, 6]);
        assert_eq!(padded.row(5).to_vec(), vec![1, 2]);
        assert_eq!(padded.row(6).to_vec(), vec![3, 4]);
    }

    #[test]
    fn fast_2x_linear_matches_generic_axis_taps() {
        // Test odd/even/singleton dimensions, multi-channel, and strided BGR view (from BGRA crop).
        let bgra = Array3::from_shape_fn((29, 31, 4), |(y, x, c)| {
            ((y * 37 + x * 53 + c * 97) % 256) as u8
        });
        let bgr_strided = bgra.slice(s![3..28, 2..29, 0..3]);
        let fast_hwc = resize_u8_hwc_2x_linear(bgr_strided);

        // Reference via explicit AxisTaps path (generic dimensions by validating small and odd shapes too).
        let (sh, sw, c) = bgr_strided.dim();
        let xtaps = build_axis_taps(sw, sw * 2, Interpolation::Linear);
        let ytaps = build_axis_taps(sh, sh * 2, Interpolation::Linear);
        let mut horiz = vec![0.0f64; sh * sw * 2 * c];
        for sy in 0..sh {
            for dx in 0..(sw * 2) {
                let xspan = xtaps.span(dx);
                let base = (sy * sw * 2 + dx) * c;
                for &(sx, w) in xspan {
                    for ch in 0..c {
                        horiz[base + ch] += bgr_strided[[sy, sx, ch]] as f64 * w;
                    }
                }
            }
        }
        let mut ref_hwc = Array3::<u8>::zeros((sh * 2, sw * 2, c));
        for dy in 0..(sh * 2) {
            let yspan = ytaps.span(dy);
            for dx in 0..sw * 2 {
                let mut acc = [0.0f64; 3];
                for &(sy, w) in yspan {
                    let base = (sy * sw * 2 + dx) * c;
                    for ch in 0..c {
                        acc[ch] += horiz[base + ch] * w;
                    }
                }
                for ch in 0..3 {
                    ref_hwc[[dy, dx, ch]] = acc[ch].round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        assert_eq!(fast_hwc, ref_hwc);

        // Verify singleton dimension edge case (1x1 -> 2x2)
        let one = Array3::from_shape_vec((1, 1, 3), vec![12u8, 200, 255]).unwrap();
        let up_one = resize_u8_hwc(one.view(), 2, 2, Interpolation::Linear).unwrap();
        assert_eq!(up_one[[0, 0, 1]], 200);
        assert_eq!(up_one[[1, 1, 2]], 255);

        // Verify resize_f32 bit-exactness with generic build_axis_taps
        let f_in = Array2::from_shape_fn((17, 19), |(y, x)| (y * 19 + x) as f32 * 0.137 - 5.0);
        let fast_f32 = resize_f32_2x_linear(f_in.view());
        let fx = build_axis_taps(19, 38, Interpolation::Linear);
        let fy = build_axis_taps(17, 34, Interpolation::Linear);
        let mut fh = vec![0.0f64; 17 * 38];
        for sy in 0..17 {
            for dx in 0..38 {
                fh[sy * 38 + dx] = fx
                    .span(dx)
                    .iter()
                    .map(|&(sx, w)| f_in[[sy, sx]] as f64 * w)
                    .sum();
            }
        }
        for dy in 0..34 {
            let yspan = fy.span(dy);
            for dx in 0..38 {
                let v: f64 = yspan.iter().map(|&(sy, w)| fh[sy * 38 + dx] * w).sum();
                assert_eq!(fast_f32[[dy, dx]].to_bits(), (v as f32).to_bits());
            }
        }
    }

    #[test]
    fn fast_resize_matches_reference_bitwise_across_modes() {
        let gray_big = Array2::from_shape_fn((101, 127), |(y, x)| {
            ((y * 59 + x * 83 + y * x * 13) % 256) as u8
        });
        let gray_view = gray_big.slice(s![3..91, 5..117]); // 88x112
        for &(dw, dh) in &[(56usize, 44usize), (73, 51), (120, 95), (56, 88)] {
            for &interp in &[
                Interpolation::Nearest,
                Interpolation::Linear,
                Interpolation::Area,
                Interpolation::Cubic,
            ] {
                let got = resize_u8(gray_view, dw, dh, interp).unwrap();
                let (sh, sw) = gray_view.dim();
                let xt = build_axis_taps(sw, dw, interp);
                let yt = build_axis_taps(sh, dh, interp);
                let mut hbuf = vec![0.0f64; sh * dw];
                for sy in 0..sh {
                    for dx in 0..dw {
                        let mut a = 0.0f64;
                        for &(sx, w) in xt.span(dx) {
                            a += gray_view[[sy, sx]] as f64 * w;
                        }
                        hbuf[sy * dw + dx] = a;
                    }
                }
                for dy in 0..dh {
                    for dx in 0..dw {
                        let mut a = 0.0f64;
                        for &(sy, w) in yt.span(dy) {
                            a += hbuf[sy * dw + dx] * w;
                        }
                        let exp = a.round().clamp(0.0, 255.0) as u8;
                        assert_eq!(got[[dy, dx]], exp, "u8 {interp:?} ({dw},{dh}) at ({dy},{dx})");
                    }
                }
            }
        }

        let bgra = Array3::from_shape_fn((64, 84, 4), |(y, x, c)| {
            ((y * 31 + x * 71 + c * 19) % 256) as u8
        });
        let bgr_strided = bgra.slice(s![2..58, 4..76, 0..3]); // 56x72x3
        for &(dw, dh) in &[(36usize, 28usize), (47, 33), (90, 70)] {
            for &interp in &[
                Interpolation::Nearest,
                Interpolation::Linear,
                Interpolation::Area,
                Interpolation::Cubic,
            ] {
                let got = resize_u8_hwc(bgr_strided, dw, dh, interp).unwrap();
                let (sh, sw, c) = bgr_strided.dim();
                let xt = build_axis_taps(sw, dw, interp);
                let yt = build_axis_taps(sh, dh, interp);
                let mut hbuf = vec![0.0f64; sh * dw * c];
                for sy in 0..sh {
                    for dx in 0..dw {
                        for &(sx, w) in xt.span(dx) {
                            for ch in 0..c {
                                hbuf[(sy * dw + dx) * c + ch] +=
                                    bgr_strided[[sy, sx, ch]] as f64 * w;
                            }
                        }
                    }
                }
                for dy in 0..dh {
                    for dx in 0..dw {
                        for ch in 0..c {
                            let mut a = 0.0f64;
                            for &(sy, w) in yt.span(dy) {
                                a += hbuf[(sy * dw + dx) * c + ch] * w;
                            }
                            let exp = a.round().clamp(0.0, 255.0) as u8;
                            assert_eq!(
                                got[[dy, dx, ch]],
                                exp,
                                "hwc {interp:?} ({dw},{dh}) at ({dy},{dx},{ch})"
                            );
                        }
                    }
                }
            }
        }

        let f_src = Array2::from_shape_fn((43, 53), |(y, x)| {
            ((y * 17 + x * 29) as f32) * 0.25 - 10.0
        });
        let f_view = f_src.slice(s![2..39, 3..47]);
        for &(dw, dh) in &[(22usize, 18usize), (31, 25)] {
            for &interp in &[Interpolation::Linear, Interpolation::Area, Interpolation::Cubic] {
                let got = resize_f32(f_view, dw, dh, interp).unwrap();
                let (sh, sw) = f_view.dim();
                let xt = build_axis_taps(sw, dw, interp);
                let yt = build_axis_taps(sh, dh, interp);
                let mut hbuf = vec![0.0f64; sh * dw];
                for sy in 0..sh {
                    for dx in 0..dw {
                        let mut a = 0.0f64;
                        for &(sx, w) in xt.span(dx) {
                            a += f_view[[sy, sx]] as f64 * w;
                        }
                        hbuf[sy * dw + dx] = a;
                    }
                }
                for dy in 0..dh {
                    for dx in 0..dw {
                        let mut a = 0.0f64;
                        for &(sy, w) in yt.span(dy) {
                            a += hbuf[sy * dw + dx] * w;
                        }
                        assert_eq!(
                            got[[dy, dx]].to_bits(),
                            (a as f32).to_bits(),
                            "f32 {interp:?} ({dw},{dh}) at ({dy},{dx})"
                        );
                    }
                }
            }
        }
    }
}
