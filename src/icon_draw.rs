// The PingWatch icon, drawn in code: a rounded square with a white pulse line.
// Shared by build.rs (the .exe icon) and the app (window and tray icons).

/// RGBA pixels, `size` x `size`, background colour `bg`.
pub fn draw_icon(size: u32, bg: [u8; 3]) -> Vec<u8> {
    let s = size as f32;
    let radius = s * 0.22;
    let half_w = (s * 0.085).max(1.1) / 2.0;
    let pts: [(f32, f32); 6] = [(0.16, 0.55), (0.35, 0.55), (0.46, 0.27), (0.58, 0.77), (0.67, 0.50), (0.84, 0.50)];
    let pts: Vec<(f32, f32)> = pts.iter().map(|(x, y)| (x * s, y * s)).collect();
    let mut out = vec![0u8; (size * size * 4) as usize];
    for py in 0..size {
        for px in 0..size {
            let (x, y) = (px as f32 + 0.5, py as f32 + 0.5);
            // rounded square: signed distance to the edge
            let qx = (x - s / 2.0).abs() - (s / 2.0 - radius);
            let qy = (y - s / 2.0).abs() - (s / 2.0 - radius);
            let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - radius;
            let box_a = (0.5 - outside).clamp(0.0, 1.0);
            if box_a <= 0.0 {
                continue;
            }
            // pulse line: distance to the nearest segment
            let mut d = f32::MAX;
            for w in pts.windows(2) {
                let (ax, ay) = w[0];
                let (bx, by) = w[1];
                let (vx, vy) = (bx - ax, by - ay);
                let t = (((x - ax) * vx + (y - ay) * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
                let (cx, cy) = (ax + vx * t - x, ay + vy * t - y);
                d = d.min((cx * cx + cy * cy).sqrt());
            }
            let line_a = (half_w + 0.5 - d).clamp(0.0, 1.0);
            let i = ((py * size + px) * 4) as usize;
            for c in 0..3 {
                out[i + c] = (bg[c] as f32 * (1.0 - line_a) + 255.0 * line_a).round() as u8;
            }
            out[i + 3] = (box_a * 255.0).round() as u8;
        }
    }
    out
}

/// A .ico file (32-bit BMP entries) for the given sizes.
#[allow(dead_code)]
pub fn ico_file(sizes: &[u32], bg: [u8; 3]) -> Vec<u8> {
    let mut images: Vec<Vec<u8>> = vec![];
    for &sz in sizes {
        let rgba = draw_icon(sz, bg);
        let mut b = vec![];
        let mask_row = ((sz + 31) / 32 * 4) as usize;
        let push32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
        push32(&mut b, 40);
        push32(&mut b, sz);
        push32(&mut b, sz * 2);
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&32u16.to_le_bytes());
        push32(&mut b, 0);
        push32(&mut b, sz * sz * 4 + mask_row as u32 * sz);
        for _ in 0..4 {
            push32(&mut b, 0);
        }
        for y in (0..sz).rev() {
            for x in 0..sz {
                let i = ((y * sz + x) * 4) as usize;
                b.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
            }
        }
        b.extend(std::iter::repeat_n(0u8, mask_row * sz as usize));
        images.push(b);
    }
    let mut f = vec![];
    f.extend_from_slice(&[0, 0, 1, 0]);
    f.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (sz, img) in sizes.iter().zip(&images) {
        let d = if *sz >= 256 { 0 } else { *sz as u8 };
        f.extend_from_slice(&[d, d, 0, 0]);
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&32u16.to_le_bytes());
        f.extend_from_slice(&(img.len() as u32).to_le_bytes());
        f.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        f.extend(img);
    }
    f
}
