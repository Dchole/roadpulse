//! Small, fast geometry helpers in WGS84. Distances are in metres.

const EARTH_R: f64 = 6_371_008.8;

pub fn haversine(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = p2 - p1;
    let dl = (lon2 - lon1).to_radians();
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * EARTH_R * a.sqrt().asin()
}

/// Length of a polyline given as (lon, lat) pairs.
pub fn line_length(coords: &[(f64, f64)]) -> f64 {
    coords.windows(2).map(|w| haversine(w[0].1, w[0].0, w[1].1, w[1].0)).sum()
}

/// Distance from point to a polyline (lon, lat pairs), using a local flat projection.
/// Accurate to well under a metre at the ~100 m scale we use it for.
pub fn point_line_distance(lon: f64, lat: f64, coords: &[(f64, f64)]) -> f64 {
    let kx = EARTH_R * lat.to_radians().cos() * std::f64::consts::PI / 180.0;
    let ky = EARTH_R * std::f64::consts::PI / 180.0;
    let mut best = f64::INFINITY;
    for w in coords.windows(2) {
        let (ax, ay) = ((w[0].0 - lon) * kx, (w[0].1 - lat) * ky);
        let (bx, by) = ((w[1].0 - lon) * kx, (w[1].1 - lat) * ky);
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 0.0 { (-(ax * dx + ay * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
        let (px, py) = (ax + t * dx, ay + t * dy);
        best = best.min((px * px + py * py).sqrt());
    }
    if coords.len() == 1 {
        best = haversine(lat, lon, coords[0].1, coords[0].0);
    }
    best
}

/// Split a polyline into consecutive pieces of roughly `target` metres.
/// Pieces are equal length within the line, so a 230 m way becomes 2 x 115 m.
pub fn split_line(coords: &[(f64, f64)], target: f64) -> Vec<Vec<(f64, f64)>> {
    let total = line_length(coords);
    if coords.len() < 2 || total <= 0.0 {
        return vec![];
    }
    let n = ((total / target).round() as usize).max(1);
    let piece = total / n as f64;
    let mut out = Vec::with_capacity(n);
    let mut cur = vec![coords[0]];
    let mut acc = 0.0; // distance into current piece
    for w in coords.windows(2) {
        let (a, b) = (w[0], w[1]);
        let mut seg = haversine(a.1, a.0, b.1, b.0);
        let mut start = a;
        while out.len() < n - 1 && acc + seg >= piece && seg > 0.0 {
            let t = (piece - acc) / seg;
            let p = (start.0 + (b.0 - start.0) * t, start.1 + (b.1 - start.1) * t);
            cur.push(p);
            out.push(std::mem::replace(&mut cur, vec![p]));
            seg -= piece - acc;
            start = p;
            acc = 0.0;
        }
        acc += seg;
        if cur.last() != Some(&b) {
            cur.push(b);
        }
    }
    if cur.len() >= 2 {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haversine_takoradi_to_sekondi() {
        // Market Circle, Takoradi -> Sekondi, roughly 6-8 km
        let d = haversine(4.8976, -1.7553, 4.9340, -1.7137);
        assert!(d > 5_000.0 && d < 8_000.0, "{d}");
    }

    #[test]
    fn split_preserves_length() {
        let line = vec![(-1.76, 4.89), (-1.75, 4.89), (-1.75, 4.90)];
        let total = line_length(&line);
        let parts = split_line(&line, 100.0);
        let sum: f64 = parts.iter().map(|p| line_length(p)).sum();
        assert!((sum - total).abs() < 0.5, "{sum} vs {total}");
        for p in &parts {
            let l = line_length(p);
            assert!(l > 80.0 && l < 120.0, "{l}");
        }
    }

    #[test]
    fn point_distance() {
        let line = vec![(-1.76, 4.89), (-1.75, 4.89)];
        let d = point_line_distance(-1.755, 4.8901, &line);
        assert!((d - 11.1).abs() < 0.5, "{d}");
    }
}
