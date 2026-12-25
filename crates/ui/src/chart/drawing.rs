//! Use one drawing for Iced and PNG so exports have the same labels and scope.
use super::{Chart, Kind};
use crate::design::{tone, Tone, BASE, LINE, MUTED, RAISED, SOFT, TEXT};
use iced::{color, Point};
use std::fmt::Write as _;

/// The light colours keep neighbours apart for colour-blind readers.
pub(super) const COLORS: [Tone; 12] = [
    tone(color!(0x5de0bf), color!(0x0b9478)),
    tone(color!(0x87bbff), color!(0x2a6fd6)),
    tone(color!(0xffb378), color!(0xe0730a)),
    tone(color!(0xff8995), color!(0xc92a56)),
    tone(color!(0xbb9eff), color!(0x1191b8)),
    tone(color!(0xefda7a), color!(0x5c9a22)),
    tone(color!(0x61c2d8), color!(0xc2499a)),
    tone(color!(0xf59eda), color!(0xa88500)),
    tone(color!(0xafe48f), color!(0x7d4fd6)),
    tone(color!(0x90a0fd), color!(0xb5623a)),
    tone(color!(0xe19f77), color!(0x0092a8)),
    tone(color!(0xc3d1e4), color!(0x4a5fd0)),
];

pub(super) fn short(value: &str, n: usize) -> String {
    let mut chars = value.chars().map(|c| {
        if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') {
            ' '
        } else {
            c
        }
    });
    let mut s: String = chars.by_ref().take(n).collect();
    if chars.next().is_some() {
        s.push('…');
    }
    s
}

fn label(value: &str, n: usize) -> String {
    short(value, n)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn format_number(n: f64) -> String {
    if n == 0.0 {
        return "0".into();
    }
    if !(0.001..1e7).contains(&n.abs()) {
        return format!("{n:.3e}");
    }
    format!("{n:.4}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .into()
}

pub(super) fn png(source: &str) -> Result<Vec<u8>, String> {
    let mut options = resvg::usvg::Options::default();
    options.fontdb_mut().load_system_fonts();
    let tree = resvg::usvg::Tree::from_str(source, &options).map_err(|e| e.to_string())?;
    let size = tree.size().to_int_size();
    let mut canvas =
        resvg::tiny_skia::Pixmap::new(size.width(), size.height()).ok_or("Invalid chart size")?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::identity(),
        &mut canvas.as_mut(),
    );
    canvas.encode_png().map_err(|e| e.to_string())
}

pub(super) enum Hit {
    Bar(f32, f32, f32, f32),
    Dot(Point),
    Slice(Point, f32, f32, f32),
}

impl Hit {
    pub(super) fn contains(&self, p: Point) -> bool {
        match *self {
            Self::Bar(x, y, w, h) => (x..=x + w).contains(&p.x) && (y - 3.0..=y + h + 3.0).contains(&p.y),
            Self::Dot(c) => c.distance(p) <= 8.0,
            Self::Slice(c, r, start, end) => {
                let angle = (p.x - c.x).atan2(c.y - p.y).rem_euclid(std::f32::consts::TAU);
                c.distance(p) <= r && (start..end).contains(&angle)
            }
        }
    }

    fn anchor(&self) -> Point {
        match *self {
            Self::Bar(x, y, w, _) => Point::new(x + w / 2.0, y),
            Self::Dot(c) => c,
            Self::Slice(c, r, start, end) => radial(c, r * 0.68, (start + end) / 2.0),
        }
    }
}

fn radial(c: Point, r: f32, angle: f32) -> Point {
    Point::new(c.x + r * angle.sin(), c.y - r * angle.cos())
}

// Divide before subtracting so even opposite finite extremes have a finite range.
struct Scale {
    unit: f64,
    lo: f64,
    hi: f64,
}

impl Scale {
    fn new(values: impl Iterator<Item = f64>, baseline: bool) -> Self {
        let (mut lo, mut hi) = values.fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| {
            (a.min(v), b.max(v))
        });
        if baseline || hi == lo {
            lo = lo.min(0.0);
            hi = hi.max(0.0);
        }
        if hi == lo {
            hi = 1.0;
        }
        let unit = lo.abs().max(hi.abs());
        Self {
            unit,
            lo: lo / unit,
            hi: hi / unit,
        }
    }
    fn position(&self, v: f64) -> f32 {
        ((v / self.unit - self.lo) / (self.hi - self.lo)) as f32
    }
    fn tick(&self, f: f64) -> String {
        format_number((self.lo + (self.hi - self.lo) * f).clamp(-1.0, 1.0) * self.unit)
    }
}

impl Chart {
    fn color(&self, i: usize) -> Tone {
        COLORS[(self.color + i) % COLORS.len()]
    }

    pub(super) fn draw(&self, w: f32, h: f32, hover: Option<usize>) -> (String, Vec<Hit>) {
        let color = self.color(0);
        let max_chars = ((w - 90.0) / 21.0) as usize;
        let y = label(&self.fields[self.y].1, max_chars);
        let x = label(&self.fields[self.x].1, max_chars);
        let mut art = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}">
<rect width="100%" height="100%" fill="{BASE}"/>
<g font-family="Segoe UI, Arial, DejaVu Sans, Liberation Sans, sans-serif" font-size="12" fill="{SOFT}">
<rect x="24" y="24" width="11" height="11" rx="3" fill="{color}"/>
<text x="46" y="36" font-weight="bold" font-size="18" fill="{TEXT}">{y} by {x}</text>
<text x="24" y="59">{}</text>"##,
            self.note
        );
        let hits = if self.kind == Kind::Pie {
            self.pie(&mut art, w, h)
        } else {
            self.axes(&mut art, w, h)
        };
        if let Some(i) = hover.filter(|&i| i < hits.len()) {
            let at = hits[i].anchor();
            let d = &self.data[i];
            let tx = (at.x - 112.0).clamp(6.0, w - 230.0);
            let ty = if at.y < 145.0 { at.y + 12.0 } else { at.y - 73.0 };
            let _ = write!(
                art,
                r##"<g transform="translate({tx} {ty})"><rect width="224" height="59" rx="7" stroke="{MUTED}" fill="{RAISED}"/>
<text x="13" y="21">{}</text><text x="13" y="44" font-size="15" font-weight="bold" fill="{TEXT}">{}</text></g>"##,
                label(&d.label, 21),
                format_number(d.y)
            );
        }
        art.push_str("</g></svg>");
        (art, hits)
    }

    fn axes(&self, art: &mut String, w: f32, h: f32) -> Vec<Hit> {
        let bars = self.kind == Kind::Bars;
        let scatter = self.kind == Kind::Scatter;
        let ys = Scale::new(self.data.iter().map(|d| d.y), bars);
        let xs = Scale::new(self.data.iter().map(|d| d.x), false);
        let left = 91.0;
        let bottom = h - 46.0;
        let width = w - left - 46.0;
        let height = bottom - 97.0;
        let step = width / self.data.len() as f32;
        let color = self.color(0);
        let y_pos = |v| bottom - ys.position(v) * height;
        let x_pos = |i: usize| {
            if scatter {
                left + width * xs.position(self.data[i].x)
            } else {
                left + step * (i as f32 + 0.5)
            }
        };
        let ticks = if height < 140.0 { 2 } else { 5 };
        for i in 0..=ticks {
            let f = i as f32 / ticks as f32;
            let y = bottom - f * height;
            let _ = write!(
                art,
                r##"<path d="M{left} {y}h{width}" stroke="{LINE}"/><text x="77" y="{}" text-anchor="end">{}</text>"##,
                y + 4.0,
                ys.tick(i as f64 / ticks as f64)
            );
        }
        let baseline = if bars { y_pos(0.0) } else { bottom };
        let _ = write!(
            art,
            r##"<path d="M{left} {baseline}h{width}" stroke="{MUTED}"/>"##
        );
        if scatter {
            let n = (width / 95.0).floor().clamp(1.0, 8.0) as usize;
            for i in 0..=n {
                let f = i as f32 / n as f32;
                let _ = write!(
                    art,
                    r#"<text x="{}" y="{}" text-anchor="middle">{}</text>"#,
                    left + width * f,
                    bottom + 24.0,
                    xs.tick(i as f64 / n as f64)
                );
            }
        }
        if self.kind == Kind::Line {
            let _ = write!(
                art,
                r#"<polyline stroke="{color}" stroke-width="2.5" stroke-linejoin="round" fill="none" points=""#
            );
            for (i, d) in self.data.iter().enumerate() {
                let _ = write!(art, "{},{} ", x_pos(i), y_pos(d.y));
            }
            art.push_str("\"/>");
        }
        let stride = (72.0 / step).ceil().max(1.0) as usize;
        let mut hits = Vec::with_capacity(self.data.len());
        for (i, d) in self.data.iter().enumerate() {
            let x = x_pos(i);
            let y = y_pos(d.y);

            if !scatter && i % stride == 0 {
                let n = ((stride as f32 * step / 8.0) as usize).clamp(3, 12);
                let _ = write!(
                    art,
                    r#"<text x="{x}" y="{}" text-anchor="middle">{}</text>"#,
                    bottom + 24.0,
                    label(&d.label, n)
                );
            }
            if bars {
                let bw = (step * 0.65).min(100.0);
                let bx = x - bw / 2.0;
                let by = y.min(baseline);
                let bh = (baseline - y).abs();
                let _ = write!(
                    art,
                    r#"<rect x="{bx}" y="{by}" width="{bw}" height="{bh}" rx="{}" fill="{color}" fill-opacity="0.88"/>"#,
                    (bw / 4.0).min(4.0)
                );
                if step > 75.0 {
                    let _ = write!(
                        art,
                        r##"<text x="{x}" y="{}" text-anchor="middle" fill="{TEXT}" font-weight="bold">{}</text>"##,
                        if d.y < 0.0 { y + 15.0 } else { y - 9.0 },
                        format_number(d.y)
                    );
                }
                hits.push(Hit::Bar(bx, by, bw, bh));
            } else {
                let r = if scatter || step > 12.0 { 4.0 } else { 1.6 };
                let _ = write!(
                    art,
                    r#"<circle cx="{x}" cy="{y}" r="{r}" fill="{color}" fill-opacity="0.85"/>"#
                );
                hits.push(Hit::Dot(Point::new(x, y)));
            }
        }
        hits
    }

    fn pie(&self, art: &mut String, w: f32, h: f32) -> Vec<Hit> {
        let c = Point::new(w * 0.285, h * 0.5 + 32.0);
        let r = (w * 0.235).min((h - 108.0) * 0.5);
        let max = self.data.iter().map(|d| d.y).fold(0.0, f64::max);
        let total: f64 = self.data.iter().map(|d| d.y / max).sum();
        let gap = ((h - 94.0) / self.data.len() as f32).min(32.0);
        let mut sum = 0.0;
        let mut hits = vec![];
        let mut start = 0.0;
        for (i, d) in self.data.iter().enumerate() {
            let fraction = d.y / max / total;
            sum += d.y / max;
            let end = (sum / total * std::f64::consts::TAU) as f32;
            let color = self.color(i);
            if end - start >= std::f32::consts::TAU {
                let _ = write!(
                    art,
                    r#"<circle cx="{}" cy="{}" r="{r}" fill="{color}"/>"#,
                    c.x, c.y
                );
            } else if end > start {
                let a = radial(c, r, start);
                let b = radial(c, r, end);
                let large = u8::from(end - start > std::f32::consts::PI);
                let _ = write!(
                    art,
                    r##"<path d="M{} {}L{} {}A{r} {r} 0 {large} 1 {} {}Z" fill="{color}" stroke="{BASE}" stroke-width="2"/>"##,
                    c.x, c.y, a.x, a.y, b.x, b.y
                );
            }
            let y = c.y + (i as f32 - (self.data.len() - 1) as f32 * 0.5) * gap;
            let x = w * 0.57;
            let n = ((w - x - 105.0) / 8.0).clamp(3.0, 32.0) as usize;
            let _ = write!(
                art,
                r##"<rect x="{x}" y="{}" width="10" height="10" rx="2" fill="{color}"/><text x="{}" y="{}" fill="{TEXT}">{}</text><text x="{}" y="{}" text-anchor="end">{:.1}%</text>"##,
                y - 5.0,
                x + 20.0,
                y + 4.0,
                label(&d.label, n),
                w - 26.0,
                y + 4.0,
                fraction * 100.0
            );
            hits.push(Hit::Slice(c, r, start, end));
            start = end;
        }
        hits
    }
}
