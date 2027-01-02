//! 文字检测与版面排序：
//! - DB 概率图 -> 8 连通域 + 框内均值 `box_thresh` 过滤 + PCA 倾角检测
//! - 保留独立窄高符号（代码花括号 `}`/`{`、积分号、小标点）
//! - 识别竖排文本行 (`vertical = true`)
//! - 多栏版面 XY-Cut 阅读顺序排序（同时避免误拆表格列）

use ort::{session::Session, value::Tensor};

/// 检测框外扩比例（防止 ∫ ∑ | √ 等上下延伸被截断）
pub(crate) const UNCLIP_RATIO: f32 = 1.5;
/// DBNet 像素二值化阈值
const PIXEL_THRESH: f32 = 0.30;
/// DBNet 候选框内平均概率阈值（过滤淡噪点，减少无效识别）
const BOX_THRESH: f32 = 0.48;

#[derive(Clone, Debug)]
pub(crate) struct RotBox {
    pub cx: f32,
    pub cy: f32,
    pub major: f32,
    pub minor: f32,
    pub angle_deg: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct DetBox {
    pub box4: [f32; 4],
    pub rot: Option<RotBox>,
    pub vertical: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct DetResult {
    pub boxes: Vec<DetBox>,
    pub multi_column: bool,
    pub has_vertical: bool,
}

pub(crate) fn detect_boxes(
    det: &mut Session,
    det_in: &str,
    rgb: &[u8],
    w: usize,
    h: usize,
) -> Result<DetResult, String> {
    let ph = (32 - h % 32) % 32;
    let pw = (32 - w % 32) % 32;
    let rw = w + pw;
    let rh = h + ph;

    let mean = [0.485f32, 0.456f32, 0.406f32];
    let std = [0.229f32, 0.224f32, 0.225f32];
    let mut lut_r = [0.0f32; 256];
    let mut lut_g = [0.0f32; 256];
    let mut lut_b = [0.0f32; 256];
    for v in 0..256 {
        let x = v as f32 / 255.0;
        lut_r[v] = (x - mean[0]) / std[0];
        lut_g[v] = (x - mean[1]) / std[1];
        lut_b[v] = (x - mean[2]) / std[2];
    }
    let pad_val = [-mean[0] / std[0], -mean[1] / std[1], -mean[2] / std[2]];
    let plane = rw * rh;
    let mut input = vec![0.0f32; 3 * plane];
    for c in 0..3 {
        input[c * plane..(c + 1) * plane].fill(pad_val[c]);
    }
    for y in 0..h {
        let row_dst = y * rw;
        let row_src = y * w * 3;
        for x in 0..w {
            let s = row_src + x * 3;
            let d = row_dst + x;
            input[d] = lut_r[rgb[s] as usize];
            input[plane + d] = lut_g[rgb[s + 1] as usize];
            input[2 * plane + d] = lut_b[rgb[s + 2] as usize];
        }
    }

    let tensor = Tensor::from_array(([1usize, 3, rh, rw], input))
        .map_err(|e| format!("构建 det 输入张量失败: {e}"))?;
    let outs = det
        .run(ort::inputs![det_in => tensor])
        .map_err(|e| format!("det 推理失败: {e}"))?;
    let (shape, probs) = outs[0]
        .try_extract_tensor::<f32>()
        .map_err(|e| format!("提取 det 输出失败: {e}"))?;
    if shape.len() != 4 || shape[2] <= 0 || shape[3] <= 0 {
        return Err(format!("det 输出维度异常: {shape:?}"));
    }
    let out_h = shape[2] as usize;
    let out_w = shape[3] as usize;
    let needed = out_h
        .checked_mul(out_w)
        .ok_or_else(|| "det 输出尺寸溢出".to_string())?;
    if probs.len() < needed {
        return Err("det 输出缓冲区长度不足".to_string());
    }

    let mut raw_boxes: Vec<DetBox> = Vec::new();
    for comp in components_boxes(probs, out_w, out_h, PIXEL_THRESH) {
        let bw = comp.x2 - comp.x1;
        let bh = comp.y2 - comp.y1;
        let mean_prob = comp.prob_sum / (comp.area.max(1) as f64);
        if mean_prob < BOX_THRESH as f64 {
            continue;
        }
        // 允许高置信度的窄高符号（代码花括号 `}` / `{`、积分号、下标）通过
        let is_small_symbol = bw >= 3 && bh >= 7 && comp.area >= 12 && mean_prob >= 0.62;
        if !is_small_symbol && (comp.area < 16 || bw < 5 || bh < 4) {
            continue;
        }
        let rot = pca_tilt_box(&comp);
        let unclipped = unclip(
            [comp.x1 as f32, comp.y1 as f32, comp.x2 as f32, comp.y2 as f32],
            UNCLIP_RATIO,
        );
        let uw = (unclipped[2] - unclipped[0]).max(1.0);
        let uh = (unclipped[3] - unclipped[1]).max(1.0);
        // 细长竖条视为竖排文字（排除代码单字符 `{` / `}` 等过矮框）
        let vertical = rot.is_none() && uh > uw * 2.0 && bh >= 42 && bw >= 8;
        raw_boxes.push(DetBox {
            box4: unclipped,
            rot,
            vertical,
        });
    }
    if raw_boxes.is_empty() {
        return Ok(DetResult {
            boxes: Vec::new(),
            multi_column: false,
            has_vertical: false,
        });
    }
    let merged = merge_boxes(raw_boxes);
    let has_vertical = merged.iter().any(|b| b.vertical);
    let (ordered, multi_column) = order_lines_layout(merged);
    Ok(DetResult {
        boxes: ordered,
        multi_column,
        has_vertical,
    })
}

struct Component {
    x1: usize,
    y1: usize,
    x2: usize,
    y2: usize,
    area: usize,
    prob_sum: f64,
    sx: f64,
    sy: f64,
    sxx: f64,
    syy: f64,
    sxy: f64,
}

fn sum_sq_range(a: usize, b: usize) -> f64 {
    let f = |n: f64| n * (n + 1.0) * (2.0 * n + 1.0) / 6.0;
    let hi = if b == 0 { 0.0 } else { f((b - 1) as f64) };
    let lo = if a == 0 { 0.0 } else { f((a - 1) as f64) };
    hi - lo
}

/// 高速 8 连通域 + 闭式二阶矩统计 + 框内概率求和（用于 box_thresh 过滤）。
fn components_boxes(probs: &[f32], w: usize, h: usize, thresh: f32) -> Vec<Component> {
    let mut parent: Vec<usize> = Vec::new();
    let mut comps: Vec<Component> = Vec::new();

    fn find(parent: &mut [usize], mut a: usize) -> usize {
        while parent[a] != a {
            parent[a] = parent[parent[a]];
            a = parent[a];
        }
        a
    }

    fn union(parent: &mut [usize], comps: &mut [Component], a: usize, b: usize) -> usize {
        let (mut ra, mut rb) = (find(parent, a), find(parent, b));
        if ra == rb {
            return ra;
        }
        if rb < ra {
            std::mem::swap(&mut ra, &mut rb);
        }
        parent[rb] = ra;
        let cb = &comps[rb];
        let (x1, y1, x2, y2, area, prob_sum, sx, sy, sxx, syy, sxy) = (
            cb.x1, cb.y1, cb.x2, cb.y2, cb.area, cb.prob_sum, cb.sx, cb.sy, cb.sxx, cb.syy, cb.sxy,
        );
        let ca = &mut comps[ra];
        ca.x1 = ca.x1.min(x1);
        ca.y1 = ca.y1.min(y1);
        ca.x2 = ca.x2.max(x2);
        ca.y2 = ca.y2.max(y2);
        ca.area += area;
        ca.prob_sum += prob_sum;
        ca.sx += sx;
        ca.sy += sy;
        ca.sxx += sxx;
        ca.syy += syy;
        ca.sxy += sxy;
        ra
    }

    let mut prev: Vec<(usize, usize, usize)> = Vec::new();
    let mut cur: Vec<(usize, usize, usize)> = Vec::new();

    for y in 0..h {
        cur.clear();
        let row = &probs[y * w..(y + 1) * w];
        let yf = y as f64;
        let mut x = 0usize;
        let mut pi = 0usize;
        while x < w {
            while x < w && row[x] <= thresh {
                x += 1;
            }
            if x >= w {
                break;
            }
            let s = x;
            let mut psum = 0.0f64;
            while x < w && row[x] > thresh {
                psum += row[x] as f64;
                x += 1;
            }
            let e = x;
            let len = e - s;
            let lf = len as f64;
            let sx = ((s + e - 1) as f64) * lf * 0.5;
            let sy = yf * lf;
            let sxx = sum_sq_range(s, e);
            let syy = yf * yf * lf;
            let sxy = yf * sx;

            let mut rid = parent.len();
            parent.push(rid);
            comps.push(Component {
                x1: s,
                y1: y,
                x2: e,
                y2: y + 1,
                area: len,
                prob_sum: psum,
                sx,
                sy,
                sxx,
                syy,
                sxy,
            });

            while pi < prev.len() && prev[pi].1 < s {
                pi += 1;
            }
            let mut pj = pi;
            while pj < prev.len() && prev[pj].0 <= e {
                let (_, pe, prid) = prev[pj];
                if pe >= s {
                    rid = union(&mut parent, &mut comps, rid, prid);
                }
                pj += 1;
            }
            cur.push((s, e, find(&mut parent, rid)));
        }
        prev.clear();
        for &(s, e, r) in &cur {
            prev.push((s, e, find(&mut parent, r)));
        }
    }

    comps
        .into_iter()
        .enumerate()
        .filter_map(|(i, c)| (parent[i] == i && c.area > 0).then_some(c))
        .collect()
}

fn pca_tilt_box(c: &Component) -> Option<RotBox> {
    if c.area < 80 {
        return None;
    }
    let n = c.area as f64;
    let mx = c.sx / n;
    let my = c.sy / n;
    let cxx = (c.sxx / n - mx * mx).max(0.0);
    let cyy = (c.syy / n - my * my).max(0.0);
    let cxy = c.sxy / n - mx * my;
    let diff = cxx - cyy;
    let disc = (diff * diff + 4.0 * cxy * cxy).sqrt();
    let lam1 = (cxx + cyy + disc) * 0.5;
    let lam2 = ((cxx + cyy - disc) * 0.5).max(1e-6);
    if lam1 / lam2 < 8.0 {
        return None;
    }
    let angle = (0.5 * (2.0 * cxy).atan2(diff)).to_degrees() as f32;
    let abs = angle.abs();
    if (8.0..=45.0).contains(&abs) {
        Some(RotBox {
            cx: mx as f32,
            cy: my as f32,
            major: (12.0 * lam1).sqrt().max(4.0) as f32,
            minor: (12.0 * lam2).sqrt().max(4.0) as f32,
            angle_deg: angle,
        })
    } else {
        None
    }
}

fn unclip(b: [f32; 4], ratio: f32) -> [f32; 4] {
    let w = b[2] - b[0];
    let h = b[3] - b[1];
    let d = (w * h) * ratio / (2.0 * (w + h)).max(1.0);
    [b[0] - d, b[1] - d, b[2] + d, b[3] + d]
}

fn merge_boxes(mut boxes: Vec<DetBox>) -> Vec<DetBox> {
    // 迭代合并保证传递性（A+B 合并后再与 C 相邻也能并入）
    loop {
        boxes.sort_by(|a, b| a.box4[0].partial_cmp(&b.box4[0]).unwrap_or(std::cmp::Ordering::Equal));
        let mut merged: Vec<DetBox> = Vec::with_capacity(boxes.len());
        let mut changed = false;
        for b in boxes {
            let mut placed = false;
            if b.rot.is_none() && !b.vertical {
                for m in merged.iter_mut() {
                    if m.rot.is_some() || m.vertical {
                        continue;
                    }
                    let oy1 = b.box4[1].max(m.box4[1]);
                    let oy2 = b.box4[3].min(m.box4[3]);
                    let oy = (oy2 - oy1).max(0.0);
                    let h1 = b.box4[3] - b.box4[1];
                    let h2 = m.box4[3] - m.box4[1];
                    let hmin = h1.min(h2);
                    let hmax = h1.max(h2);
                    if hmin <= 0.0 || hmin / hmax < 0.72 || oy < hmin * 0.78 {
                        continue;
                    }
                    let gap = (b.box4[0] - m.box4[2]).max(m.box4[0] - b.box4[2]);
                    if gap > hmin * 0.35 {
                        continue;
                    }
                    m.box4[0] = m.box4[0].min(b.box4[0]);
                    m.box4[1] = m.box4[1].min(b.box4[1]);
                    m.box4[2] = m.box4[2].max(b.box4[2]);
                    m.box4[3] = m.box4[3].max(b.box4[3]);
                    placed = true;
                    changed = true;
                    break;
                }
            }
            if !placed {
                merged.push(b);
            }
        }
        boxes = merged;
        if !changed {
            return boxes;
        }
    }
}

/// 网页/文档多栏阅读顺序排序（递归 XY-Cut）。
/// 只有检测到明显竖向空白沟槽、左右两侧均像多行正文（宽度足够，防止误拆表格）时才分栏。
pub(crate) fn order_lines_layout(boxes: Vec<DetBox>) -> (Vec<DetBox>, bool) {
    if boxes.len() < 6 {
        return (order_lines_simple(boxes), false);
    }
    let mut multi = false;
    let out = xy_order(boxes, 0, &mut multi);
    (out, multi)
}

fn xy_order(boxes: Vec<DetBox>, depth: usize, multi_flag: &mut bool) -> Vec<DetBox> {
    if boxes.len() < 6 || depth >= 4 {
        return order_lines_simple(boxes);
    }
    let min_x = boxes.iter().map(|b| b.box4[0]).fold(f32::INFINITY, f32::min);
    let max_x = boxes.iter().map(|b| b.box4[2]).fold(f32::NEG_INFINITY, f32::max);
    let content_w = (max_x - min_x).max(1.0);

    let mut heights: Vec<f32> = boxes
        .iter()
        .filter(|b| !b.vertical)
        .map(|b| (b.box4[3] - b.box4[1]).max(1.0))
        .collect();
    if heights.is_empty() {
        return order_lines_simple(boxes);
    }
    heights.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let med_h = heights[heights.len() / 2];

    // 剥离横跨超过 65% 宽度的通栏标题/页眉/页脚，仅对主体框找列沟槽
    let body_indices: Vec<usize> = boxes
        .iter()
        .enumerate()
        .filter(|(_, b)| (b.box4[2] - b.box4[0]) <= content_w * 0.65)
        .map(|(i, _)| i)
        .collect();
    if body_indices.len() < 6 {
        return order_lines_simple(boxes);
    }

    // X 投影（统计每个桶被多少个主体框覆盖），允许居中标题/页眉/页脚（<= 2 个）横跨中缝
    const BINS: usize = 256;
    let mut occ_cnt = [0usize; BINS];
    for &i in &body_indices {
        let b = &boxes[i].box4;
        let x0 = (((b[0] - min_x) / content_w) * (BINS - 1) as f32).clamp(0.0, (BINS - 1) as f32) as usize;
        let x1 = (((b[2] - min_x) / content_w) * (BINS - 1) as f32).clamp(0.0, (BINS - 1) as f32) as usize;
        for slot in &mut occ_cnt[x0..=x1] {
            *slot += 1;
        }
    }

    // 纵向范围（用来判断横跨中缝的框是否位于顶部页眉或底部页脚）
    let all_top = boxes.iter().map(|b| b.box4[1]).fold(f32::INFINITY, f32::min);
    let all_bot = boxes.iter().map(|b| b.box4[3]).fold(f32::NEG_INFINITY, f32::max);
    let all_h = (all_bot - all_top).max(1.0);

    let min_gap_px = (med_h * 0.9).max(content_w * 0.035);
    let mut best_gap: Option<(f32, f32)> = None; // (gap_px, split_x)
    // 先试严格空槽（0），再试容忍 <= 2 个页眉/页脚/居中标题框横跨
    for max_cross in [0usize, 2usize] {
        let mut i = 0usize;
        while i < BINS {
            if occ_cnt[i] > max_cross {
                i += 1;
                continue;
            }
            let s = i;
            while i < BINS && occ_cnt[i] <= max_cross {
                i += 1;
            }
            let e = i;
            if s == 0 || e >= BINS {
                continue;
            }
            let gap_x0 = min_x + (s as f32 / (BINS - 1) as f32) * content_w;
            let gap_x1 = min_x + (e as f32 / (BINS - 1) as f32) * content_w;
            let gap_px = gap_x1 - gap_x0;
            if gap_px < min_gap_px {
                continue;
            }
            let split_x = (gap_x0 + gap_x1) * 0.5;
            let mut left_ws = Vec::new();
            let mut right_ws = Vec::new();
            let mut invalid_cross = false;
            for b in &boxes {
                let bx0 = b.box4[0];
                let bx1 = b.box4[2];
                let bw = bx1 - bx0;
                if bx0 < split_x && bx1 > split_x {
                    // 仅允许位于顶部页眉或底部页脚区域的居中/宽标题横跨中缝，避免把正文区中段小标题提到开头或结尾
                    let cy = (b.box4[1] + b.box4[3]) * 0.5;
                    let is_edge = cy <= all_top + all_h * 0.22 || cy >= all_bot - all_h * 0.22;
                    if !is_edge {
                        invalid_cross = true;
                        break;
                    }
                    continue;
                }
                let cx = (bx0 + bx1) * 0.5;
                if cx < split_x {
                    left_ws.push(bw);
                } else {
                    right_ws.push(bw);
                }
            }
            if invalid_cross || left_ws.len() < 3 || right_ws.len() < 3 {
                continue;
            }
            // 防误拆表格：两侧平均框宽需像正文行（>= med_h * 4.2），而非短单词/数字单元格
            let l_avg = left_ws.iter().sum::<f32>() / left_ws.len() as f32;
            let r_avg = right_ws.iter().sum::<f32>() / right_ws.len() as f32;
            if l_avg < med_h * 4.2 || r_avg < med_h * 4.2 {
                continue;
            }
            let better = match best_gap {
                None => true,
                Some((bg, _)) => gap_px > bg,
            };
            if better {
                best_gap = Some((gap_px, split_x));
            }
        }
        if best_gap.is_some() {
            break;
        }
    }

    let Some((_, split_x)) = best_gap else {
        // 垂直分栏失败时，尝试按大水平空白带拆分（例如论文上方双栏正文 + 下方通栏 Figure/页脚），再递归做 XY-Cut
        if let Some((top_band, bot_band)) = split_horizontal_band(&boxes, med_h) {
            let mut out = xy_order(top_band, depth + 1, multi_flag);
            out.extend(xy_order(bot_band, depth + 1, multi_flag));
            return out;
        }
        return order_lines_simple(boxes);
    };

    let mut headers = Vec::new();
    let mut left_col = Vec::new();
    let mut right_col = Vec::new();
    let mut footers = Vec::new();
    for b in boxes {
        let bx0 = b.box4[0];
        let bx1 = b.box4[2];
        let cy = (b.box4[1] + b.box4[3]) * 0.5;
        if bx0 < split_x && bx1 > split_x {
            if cy <= (all_top + all_bot) * 0.5 {
                headers.push(b);
            } else {
                footers.push(b);
            }
        } else {
            let cx = (bx0 + bx1) * 0.5;
            if cx < split_x {
                left_col.push(b);
            } else {
                right_col.push(b);
            }
        }
    }

    // 二次确认：两栏纵向有明显重叠才算真正的多栏，而非上下错开的段落
    let ly0 = left_col.iter().map(|b| b.box4[1]).fold(f32::INFINITY, f32::min);
    let ly1 = left_col.iter().map(|b| b.box4[3]).fold(f32::NEG_INFINITY, f32::max);
    let ry0 = right_col.iter().map(|b| b.box4[1]).fold(f32::INFINITY, f32::min);
    let ry1 = right_col.iter().map(|b| b.box4[3]).fold(f32::NEG_INFINITY, f32::max);
    let v_overlap = (ly1.min(ry1) - ly0.max(ry0)).max(0.0);
    let min_col_h = (ly1 - ly0).min(ry1 - ry0).max(1.0);
    if v_overlap < min_col_h * 0.35 {
        let mut all = headers;
        all.extend(left_col);
        all.extend(right_col);
        all.extend(footers);
        return order_lines_simple(all);
    }

    *multi_flag = true;
    let mut out = order_lines_simple(headers);
    out.extend(xy_order(left_col, depth + 1, multi_flag));
    out.extend(xy_order(right_col, depth + 1, multi_flag));
    out.extend(order_lines_simple(footers));
    out
}

/// 寻找最宽的纯空白水平带（至少 `max(med_h * 2.0, 20.0)`），将通栏图表/页脚与双栏正文区干净切开。
fn split_horizontal_band(boxes: &[DetBox], med_h: f32) -> Option<(Vec<DetBox>, Vec<DetBox>)> {
    if boxes.len() < 6 {
        return None;
    }
    let min_y = boxes.iter().map(|b| b.box4[1]).fold(f32::INFINITY, f32::min);
    let max_y = boxes.iter().map(|b| b.box4[3]).fold(f32::NEG_INFINITY, f32::max);
    let total_h = (max_y - min_y).max(1.0);
    const BINS: usize = 256;
    let mut occ = [0usize; BINS];
    for b in boxes {
        let y0 = (((b.box4[1] - min_y) / total_h) * (BINS - 1) as f32).clamp(0.0, (BINS - 1) as f32) as usize;
        let y1 = (((b.box4[3] - min_y) / total_h) * (BINS - 1) as f32).clamp(0.0, (BINS - 1) as f32) as usize;
        for slot in &mut occ[y0..=y1] {
            *slot += 1;
        }
    }
    let min_gap_px = (med_h * 2.0).max(20.0);
    let mut best: Option<(f32, f32)> = None;
    let mut i = 0usize;
    while i < BINS {
        if occ[i] > 0 {
            i += 1;
            continue;
        }
        let s = i;
        while i < BINS && occ[i] == 0 {
            i += 1;
        }
        let e = i;
        if s == 0 || e >= BINS {
            continue;
        }
        let gy0 = min_y + (s as f32 / (BINS - 1) as f32) * total_h;
        let gy1 = min_y + (e as f32 / (BINS - 1) as f32) * total_h;
        let gap_px = gy1 - gy0;
        if gap_px >= min_gap_px {
            let split_y = (gy0 + gy1) * 0.5;
            let top_cnt = boxes.iter().filter(|b| (b.box4[1] + b.box4[3]) * 0.5 < split_y).count();
            let bot_cnt = boxes.len() - top_cnt;
            if top_cnt >= 2 && bot_cnt >= 2 && best.map_or(true, |(bg, _)| gap_px > bg) {
                best = Some((gap_px, split_y));
            }
        }
    }
    let (_, split_y) = best?;
    let mut top = Vec::new();
    let mut bot = Vec::new();
    for b in boxes {
        if (b.box4[1] + b.box4[3]) * 0.5 < split_y {
            top.push(b.clone());
        } else {
            bot.push(b.clone());
        }
    }
    Some((top, bot))
}

fn order_lines_simple(mut boxes: Vec<DetBox>) -> Vec<DetBox> {
    if boxes.is_empty() {
        return boxes;
    }
    boxes.sort_by(|a, b| {
        let ca = (a.box4[1] + a.box4[3]) * 0.5;
        let cb = (b.box4[1] + b.box4[3]) * 0.5;
        ca.partial_cmp(&cb).unwrap_or(std::cmp::Ordering::Equal)
    });
    struct LineGrp {
        cy: f32,
        h: f32,
        boxes: Vec<DetBox>,
    }
    let mut lines: Vec<LineGrp> = Vec::new();
    for b in boxes {
        let cy = (b.box4[1] + b.box4[3]) * 0.5;
        let bh = (b.box4[3] - b.box4[1]).max(1.0);
        if let Some(pos) = lines.iter().position(|line| {
            !b.vertical
                && !line.boxes[0].vertical
                && (cy - line.cy).abs() <= line.h.max(bh) * 0.6
        }) {
            let line = &mut lines[pos];
            let n = line.boxes.len() as f32;
            line.cy = (line.cy * n + cy) / (n + 1.0);
            line.h = line.h.max(bh);
            line.boxes.push(b);
        } else {
            lines.push(LineGrp {
                cy,
                h: bh,
                boxes: vec![b],
            });
        }
    }
    lines.sort_by(|a, b| a.cy.partial_cmp(&b.cy).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = Vec::new();
    for mut line in lines {
        line.boxes.sort_by(|a, b| {
            a.box4[0]
                .partial_cmp(&b.box4[0])
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out.extend(line.boxes);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(x1: f32, y1: f32, x2: f32, y2: f32) -> DetBox {
        DetBox {
            box4: [x1, y1, x2, y2],
            rot: None,
            vertical: false,
        }
    }

    #[test]
    fn two_column_document_reads_left_column_then_right() {
        let mut boxes = vec![
            mk(20.0, 10.0, 780.0, 40.0), // banner header
        ];
        // left column (3 lines, wide prose)
        for i in 0..3 {
            let y = 70.0 + i as f32 * 35.0;
            boxes.push(mk(20.0, y, 320.0, y + 22.0));
        }
        // right column (3 lines, wide prose)
        for i in 0..3 {
            let y = 70.0 + i as f32 * 35.0;
            boxes.push(mk(420.0, y, 760.0, y + 22.0));
        }
        let (ord, multi) = order_lines_layout(boxes);
        assert!(multi, "expected multi-column detection");
        assert!((ord[0].box4[1] - 10.0).abs() < 1.0, "header first");
        assert!(ord[1].box4[0] < 100.0 && ord[2].box4[0] < 100.0 && ord[3].box4[0] < 100.0);
        assert!(ord[4].box4[0] > 400.0 && ord[5].box4[0] > 400.0 && ord[6].box4[0] > 400.0);
    }

    #[test]
    fn two_column_document_with_full_width_figure_splits_cleanly() {
        let mut boxes = vec![
            mk(180.0, 20.0, 780.0, 46.0), // title
            mk(220.0, 60.0, 720.0, 78.0), // authors
        ];
        // left column (5 lines)
        for i in 0..5 {
            let y = 128.0 + i as f32 * 26.0;
            boxes.push(mk(40.0, y, 380.0, y + 16.0));
        }
        // right column (5 lines)
        for i in 0..5 {
            let y = 128.0 + i as f32 * 26.0;
            boxes.push(mk(515.0, y, 860.0, y + 16.0));
        }
        // full-width dark figure box text lines sitting below columns (previously blocked vertical split)
        boxes.push(mk(70.0, 470.0, 620.0, 490.0));
        boxes.push(mk(70.0, 512.0, 590.0, 530.0));
        boxes.push(mk(70.0, 548.0, 640.0, 566.0));
        // footer metadata
        boxes.push(mk(40.0, 618.0, 480.0, 636.0));
        boxes.push(mk(40.0, 642.0, 540.0, 660.0));

        let (ord, multi) = order_lines_layout(boxes);
        assert!(multi, "expected multi-column detection even with full-width Figure box below");
        assert!((ord[0].box4[1] - 20.0).abs() < 1.0, "title first");
        assert!((ord[1].box4[1] - 60.0).abs() < 1.0, "authors second");
        // All 5 left-column lines must precede all 5 right-column lines
        for k in 2..7 {
            assert!(ord[k].box4[0] < 100.0, "expected left col at idx {k}, got {:?}", ord[k].box4);
        }
        for k in 7..12 {
            assert!(ord[k].box4[0] > 500.0, "expected right col at idx {k}, got {:?}", ord[k].box4);
        }
        assert!((ord[12].box4[1] - 470.0).abs() < 1.0, "Figure 1 follows columns");
    }

    #[test]
    fn narrow_table_cells_stay_row_major() {
        let mut boxes = Vec::new();
        for r in 0..4 {
            let y = 20.0 + r as f32 * 36.0;
            boxes.push(mk(20.0, y, 70.0, y + 22.0));
            boxes.push(mk(160.0, y, 220.0, y + 22.0));
            boxes.push(mk(320.0, y, 360.0, y + 22.0));
        }
        let (ord, multi) = order_lines_layout(boxes);
        assert!(!multi, "table must not be split as prose columns");
        // Row 0 cells come before row 1
        assert!((ord[0].box4[1] - 20.0).abs() < 1.0);
        assert!((ord[1].box4[1] - 20.0).abs() < 1.0);
        assert!((ord[2].box4[1] - 20.0).abs() < 1.0);
    }
}
