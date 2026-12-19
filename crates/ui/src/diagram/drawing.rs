use super::{height, Scene, HEADER, ROW, WIDTH};
use iced::{Point, Size};
use std::collections::HashSet;
use std::fmt::Write;

fn label(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i == max {
            out.push('…');
            break;
        }
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => out.push(' '),
            _ => out.push(c),
        }
    }
    out
}

impl Scene {
    pub(super) fn export(&self) -> String {
        let (center, size) = self.bounds();
        self.svg(size, center, 1.0, None)
    }

    pub(super) fn render(&self, size: Size) -> String {
        let scale = self.scale(size);
        self.svg(size, self.center - self.pan * (1.0 / scale), scale, self.selected)
    }

    fn svg(&self, size: Size, center: Point, scale: f32, selected: Option<usize>) -> String {
        let w = size.width.max(1.0);
        let h = size.height.max(1.0);
        let dx = w / 2.0 - center.x * scale;
        let dy = h / 2.0 - center.y * scale;
        let mut svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
<defs><pattern id="dots" width="22" height="22" patternUnits="userSpaceOnUse"><circle cx="2" cy="2" r="1" fill="#2b3341"/></pattern></defs>
<rect width="100%" height="100%" fill="#11151d"/><rect width="100%" height="100%" fill="url(#dots)"/>
<g font-family="Segoe UI, Arial, DejaVu Sans, Liberation Sans, sans-serif" transform="translate({dx} {dy}) scale({scale})">"##
        );
        let mut linked = HashSet::new();
        let mut foreign = HashSet::new();
        for link in &self.schema.links {
            let (a, b) = (link.from, link.to);
            foreign.insert((a.table, a.column));
            let active = selected == Some(a.table) || selected == Some(b.table);
            if active {
                linked.extend([a.table, b.table]);
            }
            let color = if active {
                "#5de0bf"
            } else if selected.is_some() {
                "#384454"
            } else {
                "#739ac5"
            };
            let src = self.positions[a.table];
            let dst = self.positions[b.table];
            let y = src.y + HEADER + (a.column as f32 + 0.5) * ROW;
            let v = dst.y + HEADER + (b.column as f32 + 0.5) * ROW;
            if (y.max(v) + 14.0) * scale + dy < 0.0 || (y.min(v) - 14.0) * scale + dy > h {
                continue;
            }
            let (x, u, control, end) = if (src.x - dst.x).abs() >= WIDTH + 28.0 {
                let x = if src.x < dst.x { src.x + WIDTH } else { src.x };
                let u = if src.x < dst.x { dst.x } else { dst.x + WIDTH };
                (x, u, (x + u) / 2.0, (x + u) / 2.0)
            } else {
                let side = if src.x < center.x - WIDTH / 2.0 { -1.0 } else { 1.0 };
                let edge = if side > 0.0 { WIDTH } else { 0.0 };
                let bend = if side > 0.0 {
                    src.x.max(dst.x)
                } else {
                    src.x.min(dst.x)
                } + edge
                    + side * 58.0;
                (src.x + edge, dst.x + edge, bend, bend)
            };
            let first = x + (control - x).signum() * 7.0;
            let last = u + (end - u).signum() * 7.0;
            let _ = write!(
                svg,
                r#"<path d="M {first} {y} C {control} {y} {end} {v} {last} {v}" stroke="{color}" stroke-width="2.3" fill="none"/>
<circle cx="{first}" cy="{y}" r="4" fill="{color}"/><rect x="{}" y="{}" width="8" height="8" rx="1" fill="{color}"/>"#,
                last - 4.0,
                v - 4.0
            );
        }
        let order = (0..self.positions.len())
            .filter(|&i| Some(i) != selected)
            .chain(selected);
        for i in order {
            let t = &self.schema.tables[i];
            let Point { x, y } = self.positions[i];
            let height = height(t.columns.len());
            if (x + WIDTH) * scale + dx < 0.0
                || x * scale + dx > w
                || (y + height) * scale + dy < 0.0
                || y * scale + dy > h
            {
                continue;
            }
            let edge = if selected == Some(i) {
                "#5de0bf"
            } else if linked.contains(&i) {
                "#498f90"
            } else {
                "#414e62"
            };
            let opacity = if selected.is_some() && selected != Some(i) && !linked.contains(&i) {
                0.52
            } else {
                1.0
            };
            let title = label(&t.table.display_name(), 33);
            let _ = write!(
                svg,
                r##"<g transform="translate({x} {y})" opacity="{opacity}">
<rect x="2" y="5" width="{WIDTH}" height="{height}" rx="10" fill="#090d14"/>
<rect width="{WIDTH}" height="{height}" rx="10" fill="#1b212c" stroke="{edge}" stroke-width="1.6"/>
<path d="M 1 {HEADER} H 267" stroke="#354254"/>
<rect x="12" y="15" width="14" height="13" rx="2" stroke="#78b8ff" fill="none"/>
<path d="M12 20H26 M17 20V28" stroke="#78b8ff"/>
<text x="35" y="27" font-size="15" font-weight="bold" fill="#edf4ff">{title}</text>"##
            );
            for (j, col) in t.columns.iter().enumerate() {
                let key = foreign.contains(&(i, j));
                let (tag, tint) = match (col.primary_key, key) {
                    (true, true) => ("P/F", "#ffb378"),
                    (true, false) => ("PK", "#ffb378"),
                    (_, true) => ("FK", "#5de0bf"),
                    _ => ("", "#92a4bc"),
                };
                let cy = HEADER + (j as f32 + 0.5) * ROW + 5.0;
                let name = label(&col.name, 17);
                let kind = label(&col.data_type.to_lowercase(), 12);
                let _ = write!(
                    svg,
                    r##"<text x="12" y="{cy}" font-size="10" fill="{tint}" font-weight="bold">{tag}</text>
<text x="38" y="{cy}" font-size="13" fill="#dbe4f3">{name}</text>
<text x="255" y="{cy}" text-anchor="end" font-size="11" fill="#9baec8">{kind}</text>"##
                );
            }
            svg.push_str("</g>");
        }
        svg.push_str("</g></svg>");
        svg
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use castordb_core::{
        schema::{Entity, Schema},
        ColumnInfo, TableRef,
    };
    use std::sync::Arc;
    #[test]
    fn drag_and_zoom_never_clip_the_export_or_inject_markup() {
        let mut scene = Scene::new(Arc::new(Schema {
            tables: vec![Entity {
                table: TableRef {
                    schema: None,
                    name: "x<bad>&".into(),
                },
                columns: vec![ColumnInfo {
                    name: "<script>".into(),
                    data_type: "INT".into(),
                    primary_key: true,
                    nullable: false,
                }],
            }],
            links: vec![],
        }));
        let size = Size::new(960.0, 720.0);
        scene.motion(Point::new(480.0, 360.0));
        scene.press(size);
        assert_eq!(scene.selected, Some(0));
        scene.motion(Point::new(200.0, 40.0));
        assert_ne!(scene.positions[0], Point::ORIGIN);
        scene.zoom(2.0, iced::Vector::ZERO);
        let svg = scene.export();
        assert!(svg.contains("x&lt;bad&gt;&amp;"));
        assert!(svg.contains("&lt;script&gt;"));
        assert!(!svg.contains("<script>"));
        scene.arrange();
        assert_eq!(scene.positions[0], Point::ORIGIN);
    }
}
