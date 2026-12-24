use super::palette::*;
use super::{height, Scene, HEADER, ROW, WIDTH};
use crate::design as ui;
use iced::Point;
use std::fmt::Write;

pub fn label(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i == max {
            out.push('…');
            break;
        }
        match c {
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => out.push(' '),
            _ => out.push(c),
        }
    }
    out
}

fn xml(s: &str, max: usize) -> String {
    label(s, max)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Shared by the interactive viewport and the complete SVG export.
pub(super) fn curve(src: Point, from: usize, dst: Point, to: usize, center_x: f32) -> [Point; 4] {
    let y = src.y + HEADER + (from as f32 + 0.5) * ROW;
    let v = dst.y + HEADER + (to as f32 + 0.5) * ROW;

    let (x, u, control, end) = if (src.x - dst.x).abs() >= WIDTH + 28.0 {
        let x = if src.x < dst.x { src.x + WIDTH } else { src.x };
        let u = if src.x < dst.x { dst.x } else { dst.x + WIDTH };
        (x, u, (x + u) / 2.0, (x + u) / 2.0)
    } else {
        let side = if src.x < center_x - WIDTH / 2.0 { -1.0 } else { 1.0 };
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
    [
        Point::new(first, y),
        Point::new(control, y),
        Point::new(end, v),
        Point::new(last, v),
    ]
}

impl Scene {
    pub(super) fn export(&self) -> String {
        let (center, size) = self.bounds();
        let w = size.width.max(1.0);
        let h = size.height.max(1.0);
        let dx = w / 2.0 - center.x;
        let dy = h / 2.0 - center.y;
        let mut svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
<defs><pattern id="dots" width="22" height="22" patternUnits="userSpaceOnUse"><circle cx="2" cy="2" r="1" fill="{DOTS}"/></pattern></defs>
<rect width="100%" height="100%" fill="{CANVAS}"/><rect width="100%" height="100%" fill="url(#dots)"/>
<g font-family="Segoe UI, Arial, DejaVu Sans, Liberation Sans, sans-serif" transform="translate({dx} {dy})">"##
        );
        for link in &self.schema.links {
            let (a, b) = (link.from, link.to);
            let [Point { x: first, y }, c, d, Point { x: last, y: v }] = curve(
                self.positions[a.table],
                a.column,
                self.positions[b.table],
                b.column,
                center.x,
            );
            let (control, end) = (c.x, d.x);
            let color = LINK;
            let _ = write!(
                svg,
                r#"<path d="M {first} {y} C {control} {y} {end} {v} {last} {v}" stroke="{color}" stroke-width="2.3" fill="none"/>
<circle cx="{first}" cy="{y}" r="4" fill="{color}"/><rect x="{}" y="{}" width="8" height="8" rx="1" fill="{color}"/>"#,
                last - 4.0,
                v - 4.0
            );
        }
        for (i, t) in self.schema.tables.iter().enumerate() {
            let Point { x, y } = self.positions[i];
            let height = height(t.columns.len());
            let title = xml(&t.table.display_name(), 33);
            let _ = write!(
                svg,
                r##"<g transform="translate({x} {y})">
<rect x="2" y="5" width="{WIDTH}" height="{height}" rx="10" fill="{SHADOW}"/>
<rect width="{WIDTH}" height="{height}" rx="10" fill="{CARD}" stroke="{CARD_EDGE}" stroke-width="1.6"/>
<path d="M 1 {HEADER} H 267" stroke="{RULE}"/>
<rect x="12" y="15" width="14" height="13" rx="2" stroke="{GLYPH}" fill="none"/>
<path d="M12 20H26 M17 20V28" stroke="{GLYPH}"/>
<text x="35" y="27" font-size="15" font-weight="bold" fill="{TITLE}">{title}</text>"##
            );
            for (j, col) in t.columns.iter().enumerate() {
                let key = self.foreign[i][j];
                let (tag, tint) = match (col.primary_key, key) {
                    (true, true) => ("P/F", ui::ORANGE),
                    (true, false) => ("PK", ui::ORANGE),
                    (_, true) => ("FK", ui::ACCENT),
                    _ => ("", ui::MUTED),
                };
                let cy = HEADER + (j as f32 + 0.5) * ROW + 5.0;
                let name = xml(&col.name, 17);
                let kind = xml(&col.data_type.to_lowercase(), 12);
                let _ = write!(
                    svg,
                    r##"<text x="12" y="{cy}" font-size="10" fill="{tint}" font-weight="bold">{tag}</text>
<text x="38" y="{cy}" font-size="13" fill="{NAME}">{name}</text>
<text x="255" y="{cy}" text-anchor="end" font-size="11" fill="{KIND}">{kind}</text>"##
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
            ..Schema::default()
        }));
        let size = iced::Size::new(960.0, 720.0);
        let hit = scene.hit(size, Point::new(480.0, 360.0));
        assert_eq!(hit, Some(0));
        scene.drag_by(hit, iced::Vector::new(-280.0, -320.0));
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
