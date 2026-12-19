//! Squarified treemap layout (Bruls, Huizing, van Wijk): blocks whose area
//! is proportional to size, kept as close to square as possible.

use crate::layout::Area;

/// Lays out `sizes` (largest first for the best shapes) inside `area`.
/// Returns one rectangle per size, in the same order. Zero sizes get empty
/// rectangles.
pub fn squarify(sizes: &[u64], area: Area) -> Vec<Area> {
    let [x, y, w, h] = area;
    let total: f64 = sizes.iter().map(|&s| s as f64).sum();
    let mut out = vec![[x, y, 0.0, 0.0]; sizes.len()];
    if total <= 0.0 || w <= 0.0 || h <= 0.0 {
        return out;
    }
    let scale = f64::from(w) * f64::from(h) / total;
    let items: Vec<(usize, f64)> = sizes
        .iter()
        .enumerate()
        .filter(|(_, s)| **s > 0)
        .map(|(i, &s)| (i, s as f64 * scale))
        .collect();

    let mut rect = [f64::from(x), f64::from(y), f64::from(w), f64::from(h)];
    let mut row: Vec<(usize, f64)> = Vec::new();
    for item in items {
        let side = rect[2].min(rect[3]);
        let mut with = row.clone();
        with.push(item);
        if row.is_empty() || worst(&with, side) <= worst(&row, side) {
            row = with;
        } else {
            place_row(&row, &mut rect, &mut out);
            row = vec![item];
        }
    }
    place_row(&row, &mut rect, &mut out);
    out
}

/// The worst aspect ratio in `row` if laid along a side of length `side`.
fn worst(row: &[(usize, f64)], side: f64) -> f64 {
    let sum: f64 = row.iter().map(|r| r.1).sum();
    let (min, max) = row.iter().fold((f64::MAX, 0.0_f64), |(lo, hi), r| {
        (lo.min(r.1), hi.max(r.1))
    });
    if sum <= 0.0 || min <= 0.0 {
        return f64::MAX;
    }
    let side2 = side * side;
    (side2 * max / (sum * sum)).max(sum * sum / (side2 * min))
}

/// Places `row` along the shorter side of `rect` and shrinks `rect`.
fn place_row(row: &[(usize, f64)], rect: &mut [f64; 4], out: &mut [Area]) {
    let sum: f64 = row.iter().map(|r| r.1).sum();
    if row.is_empty() || sum <= 0.0 {
        return;
    }
    let [x, y, w, h] = *rect;
    if w >= h {
        // A column on the left, items stacked top to bottom.
        let col_w = sum / h;
        let mut cy = y;
        for &(i, a) in row {
            let ih = a / col_w;
            out[i] = [x as f32, cy as f32, col_w as f32, ih as f32];
            cy += ih;
        }
        *rect = [x + col_w, y, (w - col_w).max(0.0), h];
    } else {
        // A row on top, items left to right.
        let row_h = sum / w;
        let mut cx = x;
        for &(i, a) in row {
            let iw = a / row_h;
            out[i] = [cx as f32, y as f32, iw as f32, row_h as f32];
            cx += iw;
        }
        *rect = [x, y + row_h, w, (h - row_h).max(0.0)];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(a: &Area) -> f32 {
        a[2] * a[3]
    }

    fn overlap(a: &Area, b: &Area) -> f32 {
        let w = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
        let h = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
        w.max(0.0) * h.max(0.0)
    }

    #[test]
    fn areas_are_proportional_and_fill_the_space() {
        let sizes = [600, 300, 200, 100, 50, 25, 25];
        let bounds = [10.0, 20.0, 400.0, 300.0];
        let rects = squarify(&sizes, bounds);
        let total: u64 = sizes.iter().sum();
        let mut sum = 0.0;
        for (r, &s) in rects.iter().zip(&sizes) {
            let want = 400.0 * 300.0 * s as f32 / total as f32;
            assert!((area(r) - want).abs() < 0.5, "{r:?} should be {want}");
            assert!(r[0] >= 9.99 && r[1] >= 19.99);
            assert!(r[0] + r[2] <= 410.01 && r[1] + r[3] <= 320.01, "{r:?}");
            sum += area(r);
        }
        assert!((sum - 120_000.0).abs() < 1.0);
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                assert!(overlap(a, b) < 0.01, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn equal_sizes_in_a_square_become_squares() {
        let rects = squarify(&[1, 1, 1, 1], [0.0, 0.0, 100.0, 100.0]);
        for r in rects {
            assert!(
                (r[2] - 50.0).abs() < 0.01 && (r[3] - 50.0).abs() < 0.01,
                "{r:?}"
            );
        }
    }

    #[test]
    fn shapes_stay_reasonably_square() {
        let sizes: Vec<u64> = (1..=40).rev().map(|i| i * 10).collect();
        let rects = squarify(&sizes, [0.0, 0.0, 800.0, 500.0]);
        let worst = rects
            .iter()
            .map(|r| (r[2] / r[3]).max(r[3] / r[2]))
            .fold(0.0_f32, f32::max);
        assert!(worst < 6.0, "worst aspect {worst}");
    }

    #[test]
    fn empty_and_zero_sizes() {
        assert!(squarify(&[], [0.0, 0.0, 10.0, 10.0]).is_empty());
        let rects = squarify(&[0, 5, 0], [0.0, 0.0, 10.0, 10.0]);
        assert_eq!(area(&rects[0]), 0.0);
        assert!((area(&rects[1]) - 100.0).abs() < 0.01);
        assert_eq!(squarify(&[0, 0], [0.0, 0.0, 10.0, 10.0])[1][2], 0.0);
    }
}
