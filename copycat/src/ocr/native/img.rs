//! 纯 Rust 图像处理工具（零 OpenCV / Pillow 依赖）。

use super::det::RotBox;

pub(crate) fn bgra_to_rgb(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
    let n = w * h;
    let mut rgb = vec![0u8; n * 3];
    for (dst, px) in rgb.chunks_exact_mut(3).zip(bgra.chunks_exact(4).take(n)) {
        dst[0] = px[2];
        dst[1] = px[1];
        dst[2] = px[0];
    }
    rgb
}

pub(crate) fn resize_rgb_box(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh * 3];
    let sx_scale = sw as f32 / dw as f32;
    let sy_scale = sh as f32 / dh as f32;
    let x_ranges: Vec<(usize, usize)> = (0..dw)
        .map(|dx| {
            let x0 = (dx as f32 * sx_scale).floor() as usize;
            let x1 = (((dx + 1) as f32 * sx_scale).ceil() as usize).clamp(x0 + 1, sw);
            (x0, x1)
        })
        .collect();
    for dy in 0..dh {
        let y0 = (dy as f32 * sy_scale).floor() as usize;
        let y1 = (((dy + 1) as f32 * sy_scale).ceil() as usize).clamp(y0 + 1, sh);
        let rows_cnt = (y1 - y0) as u32;
        let dst_row = dy * dw * 3;
        for (dx, &(x0, x1)) in x_ranges.iter().enumerate() {
            let mut sum = [0u32; 3];
            for sy in y0..y1 {
                let row_off = sy * sw * 3;
                for sx in x0..x1 {
                    let p = row_off + sx * 3;
                    sum[0] += src[p] as u32;
                    sum[1] += src[p + 1] as u32;
                    sum[2] += src[p + 2] as u32;
                }
            }
            let cnt = rows_cnt * (x1 - x0) as u32;
            let d = dst_row + dx * 3;
            out[d] = (sum[0] / cnt) as u8;
            out[d + 1] = (sum[1] / cnt) as u8;
            out[d + 2] = (sum[2] / cnt) as u8;
        }
    }
    out
}

pub(crate) fn resize_rgb_bilinear(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh * 3];
    let sx_scale = sw as f32 / dw as f32;
    let sy_scale = sh as f32 / dh as f32;
    let x_lut: Vec<(usize, usize, f32, f32)> = (0..dw)
        .map(|dx| {
            let sx = (dx as f32 + 0.5) * sx_scale - 0.5;
            let x0 = sx.floor().max(0.0) as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = (sx - x0 as f32).clamp(0.0, 1.0);
            (x0 * 3, x1 * 3, fx, 1.0 - fx)
        })
        .collect();
    for dy in 0..dh {
        let sy = (dy as f32 + 0.5) * sy_scale - 0.5;
        let y0 = sy.floor().max(0.0) as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = (sy - y0 as f32).clamp(0.0, 1.0);
        let inv_fy = 1.0 - fy;
        let r0 = y0 * sw * 3;
        let r1 = y1 * sw * 3;
        let dst_row = dy * dw * 3;
        for (dx, &(o0, o1, fx, inv_fx)) in x_lut.iter().enumerate() {
            let p00 = r0 + o0;
            let p10 = r0 + o1;
            let p01 = r1 + o0;
            let p11 = r1 + o1;
            let d = dst_row + dx * 3;
            for c in 0..3 {
                let a = src[p00 + c] as f32 * inv_fx + src[p10 + c] as f32 * fx;
                let b = src[p01 + c] as f32 * inv_fx + src[p11 + c] as f32 * fx;
                out[d + c] = (a * inv_fy + b * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// 自适应缩放：明显缩小时用区域平均（避免高分辨率截图缩到 48px 出现锯齿），其余情况用双线性插值。
pub(crate) fn resize_rgb_adaptive(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    if sw > dw.saturating_mul(3) / 2 || sh > dh.saturating_mul(3) / 2 {
        resize_rgb_box(src, sw, sh, dw, dh)
    } else {
        resize_rgb_bilinear(src, sw, sh, dw, dh)
    }
}

/// 采样图像四边中位背景色。
pub(crate) fn border_median_rgb(src: &[u8], sw: usize, sh: usize) -> [u8; 3] {
    if sw == 0 || sh == 0 || src.len() < 3 {
        return [255, 255, 255];
    }
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    let step_x = (sw / 32).max(1);
    let step_y = (sh / 32).max(1);
    for x in (0..sw).step_by(step_x) {
        let p_top = x * 3;
        let p_bot = ((sh - 1) * sw + x) * 3;
        rs.push(src[p_top]);
        gs.push(src[p_top + 1]);
        bs.push(src[p_top + 2]);
        rs.push(src[p_bot]);
        gs.push(src[p_bot + 1]);
        bs.push(src[p_bot + 2]);
    }
    for y in (0..sh).step_by(step_y) {
        let p_l = (y * sw) * 3;
        let p_r = (y * sw + sw - 1) * 3;
        rs.push(src[p_l]);
        gs.push(src[p_l + 1]);
        bs.push(src[p_l + 2]);
        rs.push(src[p_r]);
        gs.push(src[p_r + 1]);
        bs.push(src[p_r + 2]);
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    [rs[mid], gs[mid], bs[mid]]
}

/// 估计图像四边中位背景色并在四周添加留白边框，避免紧贴边缘的文字被 DBNet 截断。
pub(crate) fn pad_rgb_adaptive(src: &[u8], sw: usize, sh: usize, pad: usize) -> (Vec<u8>, usize, usize) {
    if pad == 0 || sw == 0 || sh == 0 {
        return (src.to_vec(), sw, sh);
    }
    let bg = border_median_rgb(src, sw, sh);

    let nw = sw + pad * 2;
    let nh = sh + pad * 2;
    let mut out = vec![0u8; nw * nh * 3];
    for px in out.chunks_exact_mut(3) {
        px.copy_from_slice(&bg);
    }
    for y in 0..sh {
        let s0 = y * sw * 3;
        let d0 = ((y + pad) * nw + pad) * 3;
        out[d0..d0 + sw * 3].copy_from_slice(&src[s0..s0 + sw * 3]);
    }
    (out, nw, nh)
}

/// 精细裁剪横向文本框：
/// 1) 剥离外边缘（顶部/底部 22%）中被 unclip 吞入的独立横向表格分隔线（与正文之间存在空行）
/// 2) 收紧过厚的上下纯背景留白，让 `}`、表格短词 `Alice`/`Bob` 等在 REC_HEIGHT=48 中保持清晰字高，
///    同时按真实墨迹外接框保留 >= 16% 边距，避免截断升部/降部/积分号。
pub(crate) fn refine_crop_rgb(src: &[u8], cw: usize, ch: usize) -> (Vec<u8>, usize, usize) {
    if cw < 8 || ch < 20 || src.len() < cw * ch * 3 {
        return (src.to_vec(), cw, ch);
    }
    let bg = border_median_rgb(src, cw, ch);
    let mut row_max_diff = vec![0u8; ch];
    let mut global_max_diff = 0u8;
    for y in 0..ch {
        let row = &src[y * cw * 3..(y + 1) * cw * 3];
        let mut rmax = 0u8;
        for px in row.chunks_exact(3) {
            let d = px[0]
                .abs_diff(bg[0])
                .max(px[1].abs_diff(bg[1]))
                .max(px[2].abs_diff(bg[2]));
            if d > rmax {
                rmax = d;
            }
        }
        row_max_diff[y] = rmax;
        if rmax > global_max_diff {
            global_max_diff = rmax;
        }
    }
    if global_max_diff < 20 {
        return (src.to_vec(), cw, ch);
    }
    let ink_th = (global_max_diff / 4).clamp(10, 28);
    let mut ink_cnt = vec![0usize; ch];
    for y in 0..ch {
        if row_max_diff[y] < ink_th {
            continue;
        }
        let row = &src[y * cw * 3..(y + 1) * cw * 3];
        let mut cnt = 0usize;
        for px in row.chunks_exact(3) {
            let d = px[0]
                .abs_diff(bg[0])
                .max(px[1].abs_diff(bg[1]))
                .max(px[2].abs_diff(bg[2]));
            if d >= ink_th {
                cnt += 1;
            }
        }
        ink_cnt[y] = cnt;
    }

    let edge_band = (ch * 22 / 100).max(2);
    let rule_min_cnt = (cw * 72 / 100).max(6);
    let blank_max_cnt = (cw * 4 / 100).max(0);

    // 检测顶部独立横线（横线之后、正文之前至少隔 1 行空白）
    let mut safe_top = 0usize;
    let mut y = 0usize;
    while y < edge_band {
        if ink_cnt[y] >= rule_min_cnt {
            let mut r_end = y + 1;
            while r_end < edge_band && ink_cnt[r_end] >= rule_min_cnt {
                r_end += 1;
            }
            if r_end < ch && ink_cnt[r_end] <= blank_max_cnt {
                safe_top = r_end + 1;
                y = safe_top;
                continue;
            }
        }
        y += 1;
    }

    // 检测底部独立横线（横线之前、正文之后至少隔 1 行空白）
    let mut safe_bot = ch;
    let bot_limit = ch.saturating_sub(edge_band);
    let mut yb = ch;
    while yb > bot_limit {
        let idx = yb - 1;
        if ink_cnt[idx] >= rule_min_cnt {
            let mut r_start = idx;
            while r_start > bot_limit && ink_cnt[r_start - 1] >= rule_min_cnt {
                r_start -= 1;
            }
            if r_start > safe_top && ink_cnt[r_start - 1] <= blank_max_cnt {
                safe_bot = r_start - 1;
                yb = safe_bot;
                continue;
            }
        }
        yb -= 1;
    }

    if safe_bot <= safe_top + 6 {
        return (src.to_vec(), cw, ch);
    }

    let mut ink_y0 = safe_bot;
    let mut ink_y1 = safe_top;
    for ry in safe_top..safe_bot {
        if ink_cnt[ry] > 0 {
            ink_y0 = ink_y0.min(ry);
            ink_y1 = ink_y1.max(ry + 1);
        }
    }
    if ink_y1 <= ink_y0 || ink_y1 - ink_y0 < 6 {
        return (src.to_vec(), cw, ch);
    }

    let ink_h = ink_y1 - ink_y0;
    let pad_y = ((ink_h as f32 * 0.16).round() as usize).clamp(3, 8);
    let y0 = ink_y0.saturating_sub(pad_y).max(safe_top);
    let y1 = (ink_y1 + pad_y).min(safe_bot);
    let trimmed_rule = safe_top > 0 || safe_bot < ch;
    if !trimmed_rule && (y0 + (ch - y1)) < 6 {
        return (src.to_vec(), cw, ch);
    }
    if y1 <= y0 + 6 {
        return (src.to_vec(), cw, ch);
    }
    crop_rgb_rect(src, cw, ch, 0, y0, cw, y1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refine_crop_strips_bottom_rule_and_excess_margin() {
        let (cw, ch) = (60usize, 46usize);
        let mut img = vec![255u8; cw * ch * 3];
        // Text band in rows 16..30 (14px tall)
        for y in 16..30 {
            for x in 18..42 {
                let p = (y * cw + x) * 3;
                img[p..p + 3].copy_from_slice(&[20, 20, 20]);
            }
        }
        // Horizontal gray divider line at row 42 spanning entire width
        for x in 0..cw {
            let p = (42 * cw + x) * 3;
            img[p..p + 3].copy_from_slice(&[180, 180, 180]);
        }
        let (out, ow, oh) = refine_crop_rgb(&img, cw, ch);
        assert_eq!(ow, cw);
        assert!(oh < 26, "expected trimmed height < 26, got {oh}");
        // Bottom row must not be the gray rule
        let last_row = &out[(oh - 1) * ow * 3..oh * ow * 3];
        assert!(last_row.iter().all(|&v| v > 240), "bottom rule leaked");
    }

    #[test]
    fn refine_crop_keeps_uniform_and_small_crops() {
        let img = vec![250u8; 32 * 24 * 3];
        let (_, ow, oh) = refine_crop_rgb(&img, 32, 24);
        assert_eq!((ow, oh), (32, 24));
        let small = vec![0u8; 10 * 12 * 3];
        let (_, sw, sh) = refine_crop_rgb(&small, 10, 12);
        assert_eq!((sw, sh), (10, 12));
    }
}

pub(crate) fn crop_rgb_rect(
    src: &[u8],
    sw: usize,
    _sh: usize,
    x1: usize,
    y1: usize,
    x2: usize,
    y2: usize,
) -> (Vec<u8>, usize, usize) {
    let cw = x2 - x1;
    let ch = y2 - y1;
    let mut out = Vec::with_capacity(cw * ch * 3);
    for y in y1..y2 {
        let start = (y * sw + x1) * 3;
        out.extend_from_slice(&src[start..start + cw * 3]);
    }
    (out, cw, ch)
}

/// 竖排文本框逆时针旋转 90°，转为横向文本行送入识别模型。
pub(crate) fn rotate_90_ccw(src: &[u8], w: usize, h: usize) -> (Vec<u8>, usize, usize) {
    let nw = h;
    let nh = w;
    let mut out = vec![0u8; nw * nh * 3];
    for y in 0..h {
        for x in 0..w {
            let s = (y * w + x) * 3;
            let dx = y;
            let dy = w - 1 - x;
            let d = (dy * nw + dx) * 3;
            out[d..d + 3].copy_from_slice(&src[s..s + 3]);
        }
    }
    (out, nw, nh)
}

/// 对倾斜 8°~45° 的文本框按 PCA 质心与主/副轴长度做双线性旋转矫正裁剪。
pub(crate) fn crop_rotated_rgb(
    src: &[u8],
    sw: usize,
    sh: usize,
    rot: &RotBox,
    unclip_ratio: f32,
    max_side: usize,
    pad: f32,
) -> (Vec<u8>, usize, usize) {
    let cx = rot.cx;
    let cy = rot.cy;
    let rad = rot.angle_deg.to_radians();
    let cos = rad.cos();
    let sin = rad.sin();
    let d_u = (rot.major * rot.minor) * unclip_ratio / (2.0 * (rot.major + rot.minor)).max(1.0);
    // PCA sqrt(12*lam1) 对两端收窄的 DBNet 概率团会略微低估主轴全长（容易切掉倾斜首字），
    // 因此沿主轴额外留出 ~8% + 0.5*minor 水平余量。
    let extra_w = rot.major * 0.08 + (rot.minor * 0.5).max(8.0);
    let out_w = ((rot.major + extra_w + 2.0 * d_u + 2.0 * pad).round() as usize).clamp(4, max_side);
    let out_h = ((rot.minor + 2.0 * d_u + 2.0 * pad).round() as usize).clamp(4, max_side / 2);

    let sample = |x: f32, y: f32| -> [u8; 3] {
        let xi = x.round().clamp(0.0, (sw - 1) as f32) as usize;
        let yi = y.round().clamp(0.0, (sh - 1) as f32) as usize;
        let p = (yi * sw + xi) * 3;
        [src[p], src[p + 1], src[p + 2]]
    };
    let hx = out_w as f32 * 0.5;
    let hy = out_h as f32 * 0.5;
    let corner = |lx: f32, ly: f32| sample(cx + lx * cos - ly * sin, cy + lx * sin + ly * cos);
    let cs = [corner(-hx, -hy), corner(hx, -hy), corner(-hx, hy), corner(hx, hy)];
    let mut rs = [cs[0][0], cs[1][0], cs[2][0], cs[3][0]];
    let mut gs = [cs[0][1], cs[1][1], cs[2][1], cs[3][1]];
    let mut bs = [cs[0][2], cs[1][2], cs[2][2], cs[3][2]];
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let bg = [
        ((rs[1] as u16 + rs[2] as u16) / 2) as u8,
        ((gs[1] as u16 + gs[2] as u16) / 2) as u8,
        ((bs[1] as u16 + bs[2] as u16) / 2) as u8,
    ];

    let mut out = vec![0u8; out_w * out_h * 3];
    let max_sx = (sw - 1) as f32;
    let max_sy = (sh - 1) as f32;
    for dy in 0..out_h {
        let ly = dy as f32 - hy + 0.5;
        let mut sx = cx + (-hx + 0.5) * cos - ly * sin;
        let mut sy = cy + (-hx + 0.5) * sin + ly * cos;
        let dst_row = dy * out_w * 3;
        for dx in 0..out_w {
            let d = dst_row + dx * 3;
            if sx < 0.0 || sy < 0.0 || sx >= max_sx || sy >= max_sy {
                out[d..d + 3].copy_from_slice(&bg);
            } else {
                let x0 = sx.floor() as usize;
                let y0 = sy.floor() as usize;
                let fx = sx - x0 as f32;
                let fy = sy - y0 as f32;
                let inv_fx = 1.0 - fx;
                let inv_fy = 1.0 - fy;
                let p00 = (y0 * sw + x0) * 3;
                let p10 = p00 + 3;
                let p01 = p00 + sw * 3;
                let p11 = p01 + 3;
                for c in 0..3 {
                    let a = src[p00 + c] as f32 * inv_fx + src[p10 + c] as f32 * fx;
                    let b_ = src[p01 + c] as f32 * inv_fx + src[p11 + c] as f32 * fx;
                    out[d + c] = (a * inv_fy + b_ * fy).round().clamp(0.0, 255.0) as u8;
                }
            }
            sx += cos;
            sy += sin;
        }
    }
    (out, out_w, out_h)
}
