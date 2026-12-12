use eframe::egui::IconData;

pub fn app_icon() -> IconData {
    let w = 64u32;
    let h = 64u32;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);

    for y in 0..h {
        for x in 0..w {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let d_bg = rounded_rect_sdf(px, py, 32.0, 32.0, 28.0, 28.0, 12.0);
            if d_bg > 1.0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let t = py / h as f32;
            let mut col = (22.0 + 10.0 * t, 18.0 + 6.0 * t, 16.0 + 6.0 * t);
            if (-1.0..=0.8).contains(&d_bg) {
                let a = (1.0 - (d_bg + 0.1).abs()).clamp(0.0, 1.0) * 0.8;
                col = blend(col, (247.0, 76.0, 0.0), a);
            }
            let d1 = dist_seg(px, py, 16.0, 24.0, 46.5, 24.0)
                .min(dist_seg(px, py, 38.0, 16.0, 47.0, 24.0))
                .min(dist_seg(px, py, 38.0, 32.0, 47.0, 24.0));
            let d2 = dist_seg(px, py, 17.5, 40.0, 48.0, 40.0)
                .min(dist_seg(px, py, 26.0, 32.0, 17.0, 40.0))
                .min(dist_seg(px, py, 26.0, 48.0, 17.0, 40.0));
            if d1 < 3.4 {
                col = blend(col, (247.0, 76.0, 0.0), ((3.4 - d1) * 1.4).clamp(0.0, 1.0));
            }
            if d2 < 3.4 {
                col = blend(col, (255.0, 146.0, 60.0), ((3.4 - d2) * 1.4).clamp(0.0, 1.0));
            }
            let cov = (1.0 - d_bg).clamp(0.0, 1.0);
            rgba.push(col.0.clamp(0.0, 255.0) as u8);
            rgba.push(col.1.clamp(0.0, 255.0) as u8);
            rgba.push(col.2.clamp(0.0, 255.0) as u8);
            rgba.push((cov * 255.0) as u8);
        }
    }

    IconData {
        rgba,
        width: w,
        height: h,
    }
}

fn rounded_rect_sdf(x: f32, y: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let dx = (x - cx).abs() - hw + r;
    let dy = (y - cy).abs() - hh + r;
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
}

fn dist_seg(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (vx, vy) = (bx - ax, by - ay);
    let (wx, wy) = (px - ax, py - ay);
    let c1 = vx * wx + vy * wy;
    if c1 <= 0.0 {
        return (px - ax).hypot(py - ay);
    }
    let c2 = vx * vx + vy * vy;
    if c2 <= c1 {
        return (px - bx).hypot(py - by);
    }
    let t = c1 / c2;
    (px - (ax + t * vx)).hypot(py - (ay + t * vy))
}

fn blend(bg: (f32, f32, f32), fg: (f32, f32, f32), a: f32) -> (f32, f32, f32) {
    (
        bg.0 * (1.0 - a) + fg.0 * a,
        bg.1 * (1.0 - a) + fg.1 * a,
        bg.2 * (1.0 - a) + fg.2 * a,
    )
}
