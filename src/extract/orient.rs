//! Page `/Rotate` and text-matrix orientation.
//!
//! Layout heuristics assume horizontal left-to-right lines stacked down the
//! page. A `/Rotate` entry, a rotated text matrix, or a rotated `cm` leaves
//! those lines running along another axis, so this module rewrites span
//! coordinates into that reading frame after extraction.

use super::layout::{PageLayout, PathRect, SpanKind};

/// Display box plus the clockwise `/Rotate` snapped to a quadrant.
#[derive(Clone, Copy, Debug)]
pub(super) struct PageGeom {
    pub(super) rotate: i32,
    pub(super) llx: f32,
    pub(super) lly: f32,
    pub(super) urx: f32,
    pub(super) ury: f32,
}

impl PageGeom {
    pub(super) fn upright() -> Self {
        Self {
            rotate: 0,
            llx: 0.0,
            lly: 0.0,
            urx: 612.0,
            ury: 792.0,
        }
    }

    fn width(self) -> f32 {
        (self.urx - self.llx).abs().max(1.0)
    }

    fn height(self) -> f32 {
        (self.ury - self.lly).abs().max(1.0)
    }
}

/// Writing direction and baseline length recorded while a span is painted.
#[derive(Clone, Copy, Debug)]
pub(super) struct SpanGeom {
    pub(super) ux: f32,
    pub(super) uy: f32,
    pub(super) advance: f32,
}

impl SpanGeom {
    pub(super) fn horizontal(advance: f32) -> Self {
        Self {
            ux: 1.0,
            uy: 0.0,
            advance,
        }
    }
}

/// Snap a `/Rotate` value to 0/90/180/270. Negatives and values past 360
/// wrap first; non-multiples of 90 round to the nearest quadrant.
pub(super) fn normalize_rotate(value: f32) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    let mut deg = value % 360.0;
    if deg < 0.0 {
        deg += 360.0;
    }
    let snapped = (deg / 90.0).round() as i32;
    snapped.rem_euclid(4) * 90
}

/// Map a user-space point into the box displayed after `/Rotate`.
pub(super) fn rotate_point(geom: PageGeom, x: f32, y: f32) -> (f32, f32) {
    let x0 = x - geom.llx;
    let y0 = y - geom.lly;
    let w = geom.width();
    let h = geom.height();
    match geom.rotate {
        90 => (geom.llx + y0, geom.lly + (w - x0)),
        180 => (geom.llx + (w - x0), geom.lly + (h - y0)),
        270 => (geom.llx + (h - y0), geom.lly + x0),
        _ => (x, y),
    }
}

fn rotate_dir(rotate: i32, ux: f32, uy: f32) -> (f32, f32) {
    match rotate {
        90 => (uy, -ux),
        180 => (-ux, -uy),
        270 => (-uy, ux),
        _ => (ux, uy),
    }
}

fn rotate_rect(geom: PageGeom, rect: PathRect) -> PathRect {
    let (x0, y0) = rotate_point(geom, rect.x, rect.y);
    let (x1, y1) = rotate_point(geom, rect.x + rect.w, rect.y);
    let (x2, y2) = rotate_point(geom, rect.x, rect.y + rect.h);
    let (x3, y3) = rotate_point(geom, rect.x + rect.w, rect.y + rect.h);
    let min_x = x0.min(x1).min(x2).min(x3);
    let min_y = y0.min(y1).min(y2).min(y3);
    let max_x = x0.max(x1).max(x2).max(x3);
    let max_y = y0.max(y1).max(y2).max(y3);
    PathRect {
        x: min_x,
        y: min_y,
        w: (max_x - min_x).max(0.0),
        h: (max_y - min_y).max(0.0),
    }
}

/// Nearest quadrant of a writing direction, or `None` when the run is
/// skewed too far from an axis to treat as rotated body text.
fn snap_dir(ux: f32, uy: f32) -> Option<i32> {
    let len = ux.hypot(uy);
    if len <= f32::EPSILON {
        return None;
    }
    let (ux, uy) = (ux / len, uy / len);
    // ~20° around each axis: enough for a slightly skewed matrix, tight
    // enough that italic shear and small `cm` slants stay upright.
    const AXIS: f32 = 0.94;
    if ux >= AXIS {
        Some(0)
    } else if ux <= -AXIS {
        Some(180)
    } else if uy >= AXIS {
        Some(90)
    } else if uy <= -AXIS {
        Some(270)
    } else {
        None
    }
}

fn dominant_quadrant(dirs: &[SpanGeom], kinds: impl Iterator<Item = SpanKind>) -> i32 {
    let mut votes = [0.0f32; 4];
    for (geom, kind) in dirs.iter().zip(kinds) {
        if kind != SpanKind::Text {
            continue;
        }
        let Some(quad) = snap_dir(geom.ux, geom.uy) else {
            continue;
        };
        let weight = geom.advance.max(1.0);
        votes[(quad / 90) as usize] += weight;
    }
    let mut best = 0usize;
    for i in 1..4 {
        if votes[i] > votes[best] {
            best = i;
        }
    }
    (best as i32) * 90
}

/// Display transform applied to a page: `/Rotate`, then a quadrant snap of
/// the dominant writing direction.
#[derive(Clone, Copy, Debug)]
pub(super) struct PageMap {
    geom: PageGeom,
    quad: i32,
}

impl PageMap {
    pub(super) fn map_point(self, x: f32, y: f32) -> (f32, f32) {
        let (x, y) = if self.geom.rotate != 0 {
            rotate_point(self.geom, x, y)
        } else {
            (x, y)
        };
        match self.quad {
            90 => (y, -x),
            180 => (-x, -y),
            270 => (-y, x),
            _ => (x, y),
        }
    }

    pub(super) fn map_box(self, x0: f32, y0: f32, x1: f32, y1: f32) -> (f32, f32, f32, f32) {
        let corners = [
            self.map_point(x0, y0),
            self.map_point(x1, y0),
            self.map_point(x0, y1),
            self.map_point(x1, y1),
        ];
        let min_x = corners.iter().map(|p| p.0).fold(f32::MAX, f32::min);
        let min_y = corners.iter().map(|p| p.1).fold(f32::MAX, f32::min);
        let max_x = corners.iter().map(|p| p.0).fold(f32::MIN, f32::max);
        let max_y = corners.iter().map(|p| p.1).fold(f32::MIN, f32::max);
        (min_x, min_y, max_x, max_y)
    }
}

/// Rewrite `layout` so `/Rotate` and the dominant text direction read as
/// upright horizontal lines. `dirs` is parallel to `layout.spans`.
pub(super) fn orient_page_layout(
    layout: &mut PageLayout,
    dirs: &mut [SpanGeom],
    geom: PageGeom,
) -> PageMap {
    if layout.spans.is_empty() || dirs.len() != layout.spans.len() {
        return PageMap { geom, quad: 0 };
    }

    if geom.rotate != 0 {
        for (span, dir) in layout.spans.iter_mut().zip(dirs.iter_mut()) {
            let (x, y) = rotate_point(geom, span.x, span.y);
            span.x = x;
            span.y = y;
            let (ux, uy) = rotate_dir(geom.rotate, dir.ux, dir.uy);
            dir.ux = ux;
            dir.uy = uy;
        }
        for rect in &mut layout.rects {
            *rect = rotate_rect(geom, *rect);
        }
    }

    let quad = dominant_quadrant(dirs, layout.spans.iter().map(|s| s.kind));
    if quad == 0 {
        // `/Rotate` may already have turned the lines upright, but widths
        // are still the user-space x-extent and collapse on sideways text.
        if geom.rotate != 0 {
            for (span, dir) in layout.spans.iter_mut().zip(dirs.iter()) {
                if span.kind == SpanKind::Text {
                    span.width = dir.advance.max(0.0);
                }
            }
        }
        return PageMap { geom, quad: 0 };
    }

    // After `/Rotate`, map the remaining writing direction onto +x so the
    // existing top-to-bottom, left-to-right grouping applies unchanged.
    for (span, dir) in layout.spans.iter_mut().zip(dirs.iter()) {
        let (x, y) = (span.x, span.y);
        let (nx, ny) = match quad {
            90 => (y, -x),
            180 => (-x, -y),
            270 => (-y, x),
            _ => (x, y),
        };
        span.x = nx;
        span.y = ny;
        if span.kind == SpanKind::Text {
            span.width = dir.advance.max(0.0);
        }
    }
    for rect in &mut layout.rects {
        let corners = [
            (rect.x, rect.y),
            (rect.x + rect.w, rect.y),
            (rect.x, rect.y + rect.h),
            (rect.x + rect.w, rect.y + rect.h),
        ];
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        for &(x, y) in &corners {
            let (nx, ny) = match quad {
                90 => (y, -x),
                180 => (-x, -y),
                270 => (-y, x),
                _ => (x, y),
            };
            min_x = min_x.min(nx);
            min_y = min_y.min(ny);
            max_x = max_x.max(nx);
            max_y = max_y.max(ny);
        }
        rect.x = min_x;
        rect.y = min_y;
        rect.w = (max_x - min_x).max(0.0);
        rect.h = (max_y - min_y).max(0.0);
    }
    PageMap { geom, quad }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::layout::Span;

    #[test]
    fn normalize_rotate_snaps_and_wraps() {
        assert_eq!(normalize_rotate(0.0), 0);
        assert_eq!(normalize_rotate(90.0), 90);
        assert_eq!(normalize_rotate(180.0), 180);
        assert_eq!(normalize_rotate(270.0), 270);
        assert_eq!(normalize_rotate(-90.0), 270);
        assert_eq!(normalize_rotate(450.0), 90);
        assert_eq!(normalize_rotate(44.0), 0);
        assert_eq!(normalize_rotate(45.0), 90);
        assert_eq!(normalize_rotate(80.0), 90);
        assert_eq!(normalize_rotate(100.0), 90);
        assert_eq!(normalize_rotate(f32::NAN), 0);
    }

    #[test]
    fn rotate_point_matches_clockwise_display() {
        let geom = PageGeom {
            rotate: 90,
            llx: 0.0,
            lly: 0.0,
            urx: 612.0,
            ury: 792.0,
        };
        assert_eq!(rotate_point(geom, 0.0, 0.0), (0.0, 612.0));
        assert_eq!(rotate_point(geom, 0.0, 792.0), (792.0, 612.0));
        let g180 = PageGeom {
            rotate: 180,
            ..geom
        };
        assert_eq!(rotate_point(g180, 72.0, 720.0), (540.0, 72.0));
        let g270 = PageGeom {
            rotate: 270,
            ..geom
        };
        assert_eq!(rotate_point(g270, 0.0, 0.0), (792.0, 0.0));
    }

    fn text_span(x: f32, y: f32, width: f32) -> Span {
        Span {
            text: "Hi".into(),
            x,
            y,
            width,
            height: 12.0,
            font_size: 12.0,
            bold: false,
            italic: false,
            mono: false,
            kind: SpanKind::Text,
            mcid: None,
            alt: None,
            space_before: false,
            uri: None,
        }
    }

    #[test]
    fn sideways_text_is_rewritten_onto_horizontal_lines() {
        let mut layout = PageLayout {
            text: String::new(),
            spans: vec![text_span(52.0, 72.0, 0.0), text_span(72.0, 72.0, 0.0)],
            rects: vec![PathRect {
                x: 50.0,
                y: 70.0,
                w: 4.0,
                h: 40.0,
            }],
        };
        let mut dirs = vec![
            SpanGeom {
                ux: 0.0,
                uy: 1.0,
                advance: 40.0,
            },
            SpanGeom {
                ux: 0.0,
                uy: 1.0,
                advance: 40.0,
            },
        ];
        orient_page_layout(&mut layout, &mut dirs, PageGeom::upright());
        assert!(layout.spans[0].y > layout.spans[1].y);
        assert!((layout.spans[0].width - 40.0).abs() < 0.01);
        assert!((layout.rects[0].w - 40.0).abs() < 0.01);
    }

    #[test]
    fn orient_skips_empty_or_mismatched_geometry() {
        let mut empty = PageLayout::default();
        orient_page_layout(&mut empty, &mut [], PageGeom::upright());
        let mut layout = PageLayout {
            text: String::new(),
            spans: vec![text_span(10.0, 20.0, 8.0)],
            rects: Vec::new(),
        };
        orient_page_layout(&mut layout, &mut [], PageGeom::upright());
        assert_eq!(layout.spans[0].x, 10.0);
        let geom = PageGeom {
            rotate: 0,
            ..PageGeom::upright()
        };
        assert_eq!(rotate_point(geom, 3.0, 4.0), (3.0, 4.0));
        assert_eq!(normalize_rotate(f32::INFINITY), 0);
    }

    #[test]
    fn upside_down_and_clockwise_runs_become_horizontal() {
        for (ux, uy, quad_rotate) in [(-1.0, 0.0, 0), (0.0, -1.0, 0), (1.0, 0.0, 180)] {
            let mut layout = PageLayout {
                text: String::new(),
                spans: vec![text_span(100.0, 200.0, 0.0), text_span(100.0, 180.0, 0.0)],
                rects: vec![PathRect {
                    x: 90.0,
                    y: 170.0,
                    w: 20.0,
                    h: 40.0,
                }],
            };
            let mut dirs = vec![
                SpanGeom {
                    ux,
                    uy,
                    advance: 24.0,
                },
                SpanGeom {
                    ux,
                    uy,
                    advance: 24.0,
                },
            ];
            let mut geom = PageGeom::upright();
            geom.rotate = quad_rotate;
            orient_page_layout(&mut layout, &mut dirs, geom);
            assert!((layout.spans[0].width - 24.0).abs() < 0.01);
            assert!(layout.rects[0].w > 0.0 && layout.rects[0].h > 0.0);
        }
        assert!(snap_dir(0.0, 0.0).is_none());
        assert!(snap_dir(0.7, 0.7).is_none());
        let mut image_only = PageLayout {
            text: String::new(),
            spans: vec![{
                let mut s = text_span(0.0, 0.0, 1.0);
                s.kind = SpanKind::Image;
                s
            }],
            rects: Vec::new(),
        };
        let mut dirs = vec![SpanGeom::horizontal(1.0)];
        orient_page_layout(&mut image_only, &mut dirs, PageGeom::upright());
        assert_eq!(image_only.spans[0].x, 0.0);
    }
}
