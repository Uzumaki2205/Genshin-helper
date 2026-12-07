//! Clean minimap preprocessing (`ADAPT_IDEA` from BetterGI `MaskCalculator`, GPL-3.0 -> clean Rust math):
//! inverse-alpha de-blending for the 90-degree camera cone & radial rim vignette,
//! dynamic pin/waypoint icon masking, and radial teal cave-border interior masking.

use crate::heading360::shortest_angle_delta;
use crate::ops::Interpolation;
use crate::ops::resize::resize_u8_hwc;
use ndarray::{Array2, ArrayView2, ArrayView3, s};

/// Mathematically inverts Genshin's translucent white 90-degree camera view cone and outer
/// dark radial vignette on a grayscale minimap square inside the `[0.16, 0.88]` annulus.
pub fn deblend_camera_cone_and_vignette_u8(
    gray: ArrayView2<'_, u8>,
    cone_cw_deg: Option<f64>,
) -> Array2<u8> {
    let (h, w) = gray.dim();
    let mut out = gray.to_owned();
    if h < 8 || w < 8 {
        return out;
    }
    let cx = (w - 1) as f64 * 0.5;
    let cy = (h - 1) as f64 * 0.5;
    let r_max = h.min(w) as f64 * 0.5;
    let cone_ang = cone_cw_deg.filter(|a| a.is_finite());

    for y in 0..h {
        let dy = y as f64 - cy;
        for x in 0..w {
            let dx = x as f64 - cx;
            let r_norm = dx.hypot(dy) / r_max;
            if !(0.16..=0.88).contains(&r_norm) {
                continue;
            }
            let mut v = gray[[y, x]] as f64;
            if let Some(c_deg) = cone_ang {
                let px_deg = dx.atan2(-dy).to_degrees();
                let d_ang = shortest_angle_delta(px_deg, c_deg).abs();
                if d_ang <= 45.0 {
                    let a_rad = (0.44 - 0.50 * r_norm).clamp(0.0, 0.40);
                    let taper = if d_ang <= 38.0 {
                        1.0
                    } else {
                        (45.0 - d_ang) / 7.0
                    };
                    let a = (a_rad * taper).clamp(0.0, 0.45);
                    v = ((v - 255.0 * a) / (1.0 - a)).clamp(0.0, 255.0);
                }
            }
            if r_norm > 0.74 {
                let t = ((r_norm - 0.74) / 0.16).clamp(0.0, 1.0);
                let vig = (1.0 - 0.27 * t).max(0.70);
                v = (v / vig).clamp(0.0, 255.0);
            }
            out[[y, x]] = v.round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Masks neutral white pins/quest icons and saturated cyan teleport waypoints (`0`),
/// leaving terrain pixels active (`255`) with a 1-px morphological guard against icon halos.
/// When `include_white` is false, only saturated cyan waypoint markers are masked (preserving
/// neutral white terrain landmarks for Sobel edge matching).
pub fn compute_minimap_icon_mask_with_white(
    bgr: ArrayView3<'_, u8>,
    target_sz: usize,
    include_white: bool,
) -> Array2<u8> {
    compute_minimap_icon_mask_with_halo(bgr, target_sz, include_white, false)
}

/// Variant of [`compute_minimap_icon_mask_with_white`] that optionally expands halos around
/// compact cyan/blue UI icons (waypoints, statues, domains, quest diamonds) that border bright
/// white outlines, without masking large blue water/ice or standalone white snow terrain.
pub fn compute_minimap_icon_mask_with_halo(
    bgr: ArrayView3<'_, u8>,
    target_sz: usize,
    include_white: bool,
    expand_compact_icon_halos: bool,
) -> Array2<u8> {
    if target_sz == 0 || bgr.dim().2 < 3 || bgr.is_empty() {
        return Array2::from_elem((target_sz, target_sz), 255u8);
    }
    let bgr3 = if bgr.dim().2 > 3 {
        bgr.slice(s![.., .., 0..3])
    } else {
        bgr
    };
    let (h, w, _) = bgr3.dim();
    let owned_resized;
    let src = if h == target_sz && w == target_sz {
        bgr3
    } else if let Ok(r) = resize_u8_hwc(bgr3, target_sz, target_sz, Interpolation::Area) {
        owned_resized = r;
        owned_resized.view()
    } else {
        return Array2::from_elem((target_sz, target_sz), 255u8);
    };

    let mut raw = Array2::<u8>::from_elem((target_sz, target_sz), 255u8);
    for y in 0..target_sz {
        for x in 0..target_sz {
            let b = src[[y, x, 0]];
            let g = src[[y, x, 1]];
            let r = src[[y, x, 2]];
            let cmax = b.max(g).max(r);
            let cmin = b.min(g).min(r);
            let is_white_icon = include_white && cmax >= 210 && (cmax - cmin) <= 38;
            let is_cyan_icon = b >= 175 && g >= 175 && r <= 125 && b.max(g).saturating_sub(r) >= 75;
            if is_white_icon || is_cyan_icon {
                raw[[y, x]] = 0;
            }
        }
    }

    // 3x3 cross erosion of valid terrain pixels dilates masked icons by 1 px cleanly.
    let mut out = raw.clone();
    for y in 0..target_sz {
        for x in 0..target_sz {
            if raw[[y, x]] == 0 {
                continue;
            }
            let up = y == 0 || raw[[y - 1, x]] != 0;
            let dn = y + 1 >= target_sz || raw[[y + 1, x]] != 0;
            let lf = x == 0 || raw[[y, x - 1]] != 0;
            let rt = x + 1 >= target_sz || raw[[y, x + 1]] != 0;
            if !(up && dn && lf && rt) {
                out[[y, x]] = 0;
            }
        }
    }

    if expand_compact_icon_halos && target_sz >= 24 {
        let n_px = target_sz * target_sz;
        let cx = (target_sz - 1) as f64 * 0.5;
        let r_max = target_sz as f64 * 0.5;
        let mut seeds = vec![0u8; n_px];
        let mut white_px = vec![0u8; n_px];

        for y in 0..target_sz {
            let dy = y as f64 - cx;
            for x in 0..target_sz {
                let b = src[[y, x, 0]];
                let g = src[[y, x, 1]];
                let r = src[[y, x, 2]];
                let cmax = b.max(g).max(r);
                let cmin = b.min(g).min(r);
                let idx = y * target_sz + x;
                if cmax >= 215 && (cmax - cmin) <= 45 {
                    white_px[idx] = 1;
                }
                let r_norm = (x as f64 - cx).hypot(dy) / r_max;
                if r_norm >= 0.18 {
                    let is_cyan_seed =
                        b >= 175 && g >= 175 && r <= 125 && b.max(g).saturating_sub(r) >= 75;
                    let is_blue_quest =
                        b >= 185 && r <= 135 && g <= 210 && b.saturating_sub(r) >= 70;
                    if is_cyan_seed || is_blue_quest {
                        seeds[idx] = 1;
                    }
                }
            }
        }

        // Separable Chebyshev dilation of bright-white icon outlines.
        let nw_r = ((target_sz as f64 * 0.025).round() as usize).max(2);
        let mut horiz = vec![0u8; n_px];
        let mut prefix = vec![0u32; target_sz + 1];
        for y in 0..target_sz {
            let row_off = y * target_sz;
            let mut acc = 0u32;
            prefix[0] = 0;
            for x in 0..target_sz {
                acc += white_px[row_off + x] as u32;
                prefix[x + 1] = acc;
            }
            for x in 0..target_sz {
                let x0 = x.saturating_sub(nw_r);
                let x1 = (x + nw_r + 1).min(target_sz);
                if prefix[x1] > prefix[x0] {
                    horiz[row_off + x] = 1;
                }
            }
        }
        let mut near_white = vec![0u8; n_px];
        for x in 0..target_sz {
            let mut acc = 0u32;
            prefix[0] = 0;
            for y in 0..target_sz {
                acc += horiz[y * target_sz + x] as u32;
                prefix[y + 1] = acc;
            }
            for y in 0..target_sz {
                let y0 = y.saturating_sub(nw_r);
                let y1 = (y + nw_r + 1).min(target_sz);
                if prefix[y1] > prefix[y0] {
                    near_white[y * target_sz + x] = 1;
                }
            }
        }

        // 8-connected component BFS keeping only compact UI icons bordered by white.
        let max_dim = ((target_sz as f64 * 0.12).round() as usize).max(4);
        let max_area = (((n_px as f64) * 0.008).round() as usize).max(8);
        let mut visited = vec![false; n_px];
        let mut queue: Vec<usize> = Vec::new();
        let mut comp_pts: Vec<(usize, usize)> = Vec::new();
        let mut kept_pts: Vec<(usize, usize)> = Vec::new();

        for start_y in 0..target_sz {
            for start_x in 0..target_sz {
                let start_idx = start_y * target_sz + start_x;
                if seeds[start_idx] == 0 || visited[start_idx] {
                    continue;
                }
                visited[start_idx] = true;
                queue.clear();
                comp_pts.clear();
                queue.push(start_idx);

                let mut min_x = start_x;
                let mut max_x = start_x;
                let mut min_y = start_y;
                let mut max_y = start_y;
                let mut touches_white = false;

                let mut head = 0usize;
                while head < queue.len() {
                    let cur = queue[head];
                    head += 1;
                    let cy = cur / target_sz;
                    let cx_p = cur % target_sz;
                    comp_pts.push((cy, cx_p));
                    min_x = min_x.min(cx_p);
                    max_x = max_x.max(cx_p);
                    min_y = min_y.min(cy);
                    max_y = max_y.max(cy);
                    if near_white[cur] != 0 {
                        touches_white = true;
                    }

                    for dy in -1isize..=1 {
                        let ny = cy as isize + dy;
                        if ny < 0 || ny >= target_sz as isize {
                            continue;
                        }
                        for dx in -1isize..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let nx = cx_p as isize + dx;
                            if nx < 0 || nx >= target_sz as isize {
                                continue;
                            }
                            let nidx = ny as usize * target_sz + nx as usize;
                            if seeds[nidx] != 0 && !visited[nidx] {
                                visited[nidx] = true;
                                queue.push(nidx);
                            }
                        }
                    }
                }

                let bw = max_x - min_x + 1;
                let bh = max_y - min_y + 1;
                let area = comp_pts.len();
                if bw <= max_dim && bh <= max_dim && area <= max_area && touches_white {
                    kept_pts.extend_from_slice(&comp_pts);
                }
            }
        }

        if !kept_pts.is_empty() {
            let rad = ((target_sz as f64 * 0.042).round() as isize).max(2);
            let rad_sq = rad * rad;
            for (py, px) in kept_pts {
                for dy in -rad..=rad {
                    let ny = py as isize + dy;
                    if ny < 0 || ny >= target_sz as isize {
                        continue;
                    }
                    for dx in -rad..=rad {
                        if dx * dx + dy * dy > rad_sq {
                            continue;
                        }
                        let nx = px as isize + dx;
                        if nx >= 0 && nx < target_sz as isize {
                            out[[ny as usize, nx as usize]] = 0;
                        }
                    }
                }
            }
        }
    }

    out
}

/// Masks both neutral white pins and saturated cyan waypoints (`0`) for photometric floor scoring.
pub fn compute_minimap_icon_mask(bgr: ArrayView3<'_, u8>, target_sz: usize) -> Array2<u8> {
    compute_minimap_icon_mask_with_white(bgr, target_sz, true)
}

#[inline]
fn is_teal_cave_border(b: u8, g: u8, r: u8) -> bool {
    (140..=220).contains(&b)
        && (150..=225).contains(&g)
        && (40..=120).contains(&r)
        && b.saturating_sub(r) >= 40
        && g.saturating_sub(r) >= 50
}

/// Scans `72` polar rays (`5°` step) for Genshin's underground teal cave-island outline
/// (`ADAPT_IDEA` from BetterGI `CreatBgMask`). Returns `Some((mask, hit_frac))` where pixels
/// beyond `r_hit + 2 px` are masked (`0`), or `None` when fewer than `20%` of rays hit.
pub fn compute_radial_cave_interior_mask(
    bgr: ArrayView3<'_, u8>,
    target_sz: usize,
) -> Option<(Array2<u8>, f64)> {
    if target_sz < 16 || bgr.dim().2 < 3 || bgr.is_empty() {
        return None;
    }
    let bgr3 = if bgr.dim().2 > 3 {
        bgr.slice(s![.., .., 0..3])
    } else {
        bgr
    };
    let (h, w, _) = bgr3.dim();
    let owned_resized;
    let src = if h == target_sz && w == target_sz {
        bgr3
    } else {
        owned_resized = resize_u8_hwc(bgr3, target_sz, target_sz, Interpolation::Area).ok()?;
        owned_resized.view()
    };

    const N_RAYS: usize = 72;
    let cx = (target_sz - 1) as f64 * 0.5;
    let cy = (target_sz - 1) as f64 * 0.5;
    let r_max = target_sz as f64 * 0.5;
    let r_start = 0.18 * r_max;
    let r_end = 0.90 * r_max;
    let k_ang = std::f64::consts::TAU / (N_RAYS as f64);

    let mut ray_r: [Option<f64>; N_RAYS] = [None; N_RAYS];
    let mut hits = 0usize;
    for (sec, slot) in ray_r.iter_mut().enumerate() {
        let ang = sec as f64 * k_ang;
        let (sin_a, cos_a) = ang.sin_cos();
        let mut r = r_start;
        while r <= r_end {
            let ix = (cx + r * sin_a).round() as isize;
            let iy = (cy - r * cos_a).round() as isize;
            if ix >= 0 && iy >= 0 && (ix as usize) < target_sz && (iy as usize) < target_sz {
                let b = src[[iy as usize, ix as usize, 0]];
                let g = src[[iy as usize, ix as usize, 1]];
                let r_ch = src[[iy as usize, ix as usize, 2]];
                if is_teal_cave_border(b, g, r_ch) {
                    *slot = Some(r);
                    hits += 1;
                    break;
                }
            }
            r += 0.75;
        }
    }

    let hit_frac = hits as f64 / (N_RAYS as f64);
    if hit_frac < 0.20 {
        return None;
    }

    let mut caps = [r_end; N_RAYS];
    for sec in 0..N_RAYS {
        if let Some(r) = ray_r[sec] {
            caps[sec] = r + 2.0;
        } else {
            let prev = ray_r[(sec + N_RAYS - 1) % N_RAYS];
            let next = ray_r[(sec + 1) % N_RAYS];
            if let (Some(rp), Some(rn)) = (prev, next) {
                caps[sec] = 0.5 * (rp + rn) + 2.0;
            }
        }
    }

    let mut mask = Array2::<u8>::from_elem((target_sz, target_sz), 255u8);
    for y in 0..target_sz {
        let dy = y as f64 - cy;
        for x in 0..target_sz {
            let dx = x as f64 - cx;
            let rad = dx.hypot(dy);
            if rad < r_start {
                continue;
            }
            let theta = dx.atan2(-dy).rem_euclid(std::f64::consts::TAU);
            let sec = ((theta / k_ang).round() as usize) % N_RAYS;
            if rad > caps[sec] {
                mask[[y, x]] = 0;
            }
        }
    }
    Some((mask, hit_frac))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::Array3;

    #[test]
    fn deblend_camera_cone_recovers_underlying_terrain_luma() {
        let sz = 100usize;
        let orig = Array2::from_shape_fn((sz, sz), |(y, x)| {
            ((80 + ((x * 5 + y * 3) % 70)) as u8).clamp(40, 180)
        });
        let cone_cw_deg = 45.0_f64;
        let cx = (sz - 1) as f64 * 0.5;
        let cy = (sz - 1) as f64 * 0.5;
        let r_max = sz as f64 * 0.5;

        let mut blended = orig.clone();
        for y in 0..sz {
            for x in 0..sz {
                let dx = x as f64 - cx;
                let dy = y as f64 - cy;
                let r_norm = dx.hypot(dy) / r_max;
                if (0.16..=0.88).contains(&r_norm) {
                    let mut v = orig[[y, x]] as f64;
                    if r_norm > 0.74 {
                        let t = ((r_norm - 0.74) / 0.16).clamp(0.0, 1.0);
                        v *= (1.0 - 0.27 * t).max(0.70);
                    }
                    let px_deg = dx.atan2(-dy).to_degrees();
                    let d_ang = shortest_angle_delta(px_deg, cone_cw_deg).abs();
                    if d_ang <= 38.0 {
                        let a = (0.44 - 0.50 * r_norm).clamp(0.0, 0.40);
                        v = (1.0 - a) * v + 255.0 * a;
                    }
                    blended[[y, x]] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }

        let recovered = deblend_camera_cone_and_vignette_u8(blended.view(), Some(cone_cw_deg));
        let mut mae = 0.0;
        let mut cnt = 0usize;
        for y in 0..sz {
            for x in 0..sz {
                let dx = x as f64 - cx;
                let dy = y as f64 - cy;
                let r_norm = dx.hypot(dy) / r_max;
                let d_ang = shortest_angle_delta(dx.atan2(-dy).to_degrees(), cone_cw_deg).abs();
                if (0.20..=0.84).contains(&r_norm) && d_ang <= 35.0 {
                    mae += (recovered[[y, x]] as f64 - orig[[y, x]] as f64).abs();
                    cnt += 1;
                }
            }
        }
        mae /= cnt.max(1) as f64;
        assert!(mae < 2.0, "expected de-blend MAE < 2.0, got {mae:.3}");
    }

    #[test]
    fn icon_mask_zeroes_white_and_cyan_pins_and_cave_mask_clips_outside_ring() {
        let sz = 100usize;
        let mut bgr = Array3::from_elem((sz, sz, 3), 90u8);
        // Paint synthetic neutral white pin near (25, 25) and cyan WP near (70, 30)
        for y in 23..28usize {
            for x in 23..28usize {
                bgr[[y, x, 0]] = 240;
                bgr[[y, x, 1]] = 242;
                bgr[[y, x, 2]] = 245;
            }
        }
        for y in 28..33usize {
            for x in 68..73usize {
                bgr[[y, x, 0]] = 235;
                bgr[[y, x, 1]] = 215;
                bgr[[y, x, 2]] = 45;
            }
        }
        let icon_m = compute_minimap_icon_mask(bgr.view(), sz);
        assert_eq!(icon_m[[25, 25]], 0);
        assert_eq!(icon_m[[30, 70]], 0);
        assert_eq!(icon_m[[50, 15]], 255);

        // Plain terrain without teal border returns None
        assert!(compute_radial_cave_interior_mask(bgr.view(), sz).is_none());

        // Paint circular teal cave border ring at r = 28 px
        let cx = 49.5_f64;
        let cy = 49.5_f64;
        for y in 0..sz {
            for x in 0..sz {
                let rad = (x as f64 - cx).hypot(y as f64 - cy);
                if (rad - 28.0).abs() <= 1.2 {
                    bgr[[y, x, 0]] = 185;
                    bgr[[y, x, 1]] = 190;
                    bgr[[y, x, 2]] = 70;
                }
            }
        }
        let (cave_m, hit_frac) =
            compute_radial_cave_interior_mask(bgr.view(), sz).expect("teal cave ring");
        assert!(hit_frac > 0.9, "hit_frac={hit_frac}");
        assert_eq!(cave_m[[50, 50]], 255);
        assert_eq!(cave_m[[10, 50]], 0, "outside cave ring must be masked");
    }

    #[test]
    fn compact_icon_halo_masks_waypoint_teardrop_without_masking_ocean_or_snow() {
        let sz = 182usize;
        let mut bgr = Array3::from_elem((sz, sz, 3), 85u8);

        // (a) Cyan core + white teardrop waypoint near (45, 45)
        for y in 39..=51usize {
            for x in 41..=49usize {
                bgr[[y, x, 0]] = 232;
                bgr[[y, x, 1]] = 235;
                bgr[[y, x, 2]] = 238;
            }
        }
        for y in 44..=46usize {
            for x in 44..=46usize {
                bgr[[y, x, 0]] = 240;
                bgr[[y, x, 1]] = 220;
                bgr[[y, x, 2]] = 50;
            }
        }

        // (b) Blue quest diamond with white border near (135, 45)
        for y in 40..=50usize {
            for x in 130..=140usize {
                let d = (x as isize - 135).abs() + (y as isize - 45).abs();
                if (3..=5).contains(&d) {
                    bgr[[y, x, 0]] = 235;
                    bgr[[y, x, 1]] = 235;
                    bgr[[y, x, 2]] = 238;
                } else if d <= 2 {
                    bgr[[y, x, 0]] = 225;
                    bgr[[y, x, 1]] = 165;
                    bgr[[y, x, 2]] = 70;
                }
            }
        }

        // (c) Large blue ocean patch (x in 20..160, y in 120..170)
        for y in 120..170usize {
            for x in 20..160usize {
                bgr[[y, x, 0]] = 195;
                bgr[[y, x, 1]] = 160;
                bgr[[y, x, 2]] = 80;
            }
        }

        // (d) Large white snow/marble patch (x in 115..165, y in 70..115)
        for y in 70..115usize {
            for x in 115..165usize {
                bgr[[y, x, 0]] = 235;
                bgr[[y, x, 1]] = 235;
                bgr[[y, x, 2]] = 235;
            }
        }

        let mask = compute_minimap_icon_mask_with_halo(bgr.view(), sz, false, true);
        // Teardrop white body/halo around waypoint & quest diamond must be masked (0)
        assert_eq!(mask[[45, 45]], 0);
        assert_eq!(mask[[40, 45]], 0);
        assert_eq!(mask[[50, 45]], 0);
        assert_eq!(mask[[45, 135]], 0);
        assert_eq!(mask[[41, 135]], 0);
        // Ocean and snow centers must remain unmasked (255)
        assert_eq!(mask[[145, 90]], 255);
        assert_eq!(mask[[92, 140]], 255);
    }
}
