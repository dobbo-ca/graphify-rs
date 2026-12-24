//! `graph.svg`, upstream 0.9.126 `to_svg` without matplotlib: a spring layout and the SVG by
//! hand.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;
use std::path::Path;

use gostd::xml::escape_text;

use super::cypher::text;
use super::export::Error;
use super::html::MAX_NODES_FOR_VIZ;
use super::obsidian::COLORS;
use super::view::View;
use crate::fsutil::write_file_atomic;

/// Upstream's 20x14 inch figure at 72 points per inch.
const WIDTH: f64 = 1440.0;
const HEIGHT: f64 = 1008.0;
const MARGIN: f64 = 40.0;
const ITERATIONS: usize = 50;

/// networkx `spring_layout` (Fruchterman-Reingold), started on a golden-angle spiral in place
/// of random points. The result is scaled to the figure.
// ponytail: O(n²) per step, bounded by the node cap; a Barnes-Hut tree if the cap must go.
fn layout(n: usize, links: &BTreeSet<(usize, usize)>) -> Vec<(f64, f64)> {
    let mut pos: Vec<(f64, f64)> = (0..n)
        .map(|i| {
            let r = ((i as f64 + 0.5) / n as f64).sqrt() / 2.0;
            let a = i as f64 * 2.399963229728653;
            (0.5 + r * a.cos(), 0.5 + r * a.sin())
        })
        .collect();
    let k = 2.0 / ((n as f64).sqrt() + 1.0);
    let mut heat = 0.1;
    let mut moved = vec![(0.0, 0.0); n];
    for _ in 0..ITERATIONS {
        moved.fill((0.0, 0.0));
        let mut pull = |a: usize, b: usize, pos: &[(f64, f64)], spring: bool| {
            let (dx, dy) = (pos[a].0 - pos[b].0, pos[a].1 - pos[b].1);
            let d = (dx * dx + dy * dy).sqrt().max(0.01);
            let f = if spring { -d / k } else { k * k / (d * d) };
            moved[a].0 += dx * f;
            moved[a].1 += dy * f;
            moved[b].0 -= dx * f;
            moved[b].1 -= dy * f;
        };
        for a in 0..n {
            for b in a + 1..n {
                pull(a, b, &pos, false);
            }
        }
        for &(a, b) in links {
            pull(a, b, &pos, true);
        }
        for (p, m) in pos.iter_mut().zip(&moved) {
            let len = (m.0 * m.0 + m.1 * m.1).sqrt().max(0.01);
            p.0 += m.0 * heat / len;
            p.1 += m.1 * heat / len;
        }
        heat -= 0.1 / (ITERATIONS + 1) as f64;
    }

    let range = |f: fn(&(f64, f64)) -> f64| {
        let lo = pos.iter().map(f).fold(f64::INFINITY, f64::min);
        let hi = pos.iter().map(f).fold(f64::NEG_INFINITY, f64::max);
        (lo, hi - lo)
    };
    let (x, w) = range(|p| p.0);
    let (y, h) = range(|p| p.1);
    let fit = |v: f64, lo: f64, span: f64, size: f64| {
        let at = if span > 0.0 { (v - lo) / span } else { 0.5 };
        MARGIN + at * (size - 2.0 * MARGIN)
    };
    pos.iter()
        .map(|p| (fit(p.0, x, w, WIDTH), fit(p.1, y, h, HEIGHT)))
        .collect()
}

fn escape(s: &str) -> String {
    let mut out = Vec::new();
    escape_text(&mut out, s.as_bytes());
    String::from_utf8(out).unwrap_or_default()
}

/// `export svg`: nodes sized by degree and coloured by community, dashed links for all but
/// `EXTRACTED`, and a legend of the communities.
pub fn svg_from_json(json_path: &Path, labels: &Path, out_path: &Path) -> Result<(), Error> {
    let v = View::load(json_path, labels)?;
    let n = v.nodes.len();
    if n > MAX_NODES_FOR_VIZ {
        return Err(Error::Other(format!(
            "graph has {n} nodes - too large for SVG (limit: {MAX_NODES_FOR_VIZ})"
        )));
    }
    let index: HashMap<&str, usize> = v
        .ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let ends: Vec<(usize, usize, bool)> = v
        .edges
        .iter()
        .filter_map(|e| {
            let end = |k: &str| index.get(text(e, k)?.as_str()).copied();
            let sure = text(e, "confidence").is_none_or(|c| c == "EXTRACTED");
            Some((end("source")?, end("target")?, sure))
        })
        .collect();
    let links: BTreeSet<(usize, usize)> = ends
        .iter()
        .filter(|(a, b, _)| a != b)
        .map(|&(a, b, _)| (a.min(b), a.max(b)))
        .collect();
    let pos = layout(n, &links);

    let mut community = vec![0i64; n];
    for (&c, members) in &v.communities {
        for &i in members {
            community[i] = c;
        }
    }
    let color = |c: i64| format!("#{:06X}", COLORS[c.rem_euclid(10) as usize]);
    let max_degree = (0..n).map(|i| v.degree(i)).max().unwrap_or(0).max(1);
    let height = HEIGHT.max(v.communities.len() as f64 * 14.0 + 2.0 * MARGIN);

    let mut svg = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{WIDTH}\" height=\"{height}\" viewBox=\"0 0 {WIDTH} {height}\" font-family=\"DejaVu Sans, sans-serif\">\n<rect width=\"100%\" height=\"100%\" fill=\"#1a1a2e\"/>\n"
    );
    // Writing to a String cannot fail.
    for &(a, b, sure) in &ends {
        let ((x1, y1), (x2, y2)) = (pos[a], pos[b]);
        let (opacity, dash) = if sure {
            (0.6, "")
        } else {
            (0.3, " stroke-dasharray=\"2.96,1.28\"")
        };
        let _ = writeln!(
            svg,
            "<line x1=\"{x1:.1}\" y1=\"{y1:.1}\" x2=\"{x2:.1}\" y2=\"{y2:.1}\" stroke=\"#aaaaaa\" stroke-width=\"0.8\" stroke-opacity=\"{opacity}\"{dash}/>"
        );
    }
    for (i, &(x, y)) in pos.iter().enumerate() {
        // The marker area is 300 to 1500 square points.
        let r = (300.0 + 1200.0 * v.degree(i) as f64 / max_degree as f64).sqrt() / 2.0;
        let fill = color(community[i]);
        let _ = writeln!(
            svg,
            "<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"{r:.1}\" fill=\"{fill}\" fill-opacity=\"0.9\"/>"
        );
    }
    for (i, &(x, y)) in pos.iter().enumerate() {
        let _ = writeln!(
            svg,
            "<text x=\"{x:.1}\" y=\"{y:.1}\" font-size=\"7\" fill=\"#ffffff\" text-anchor=\"middle\" dominant-baseline=\"central\">{}</text>",
            escape(&v.label(i))
        );
    }
    let entries: Vec<String> = v
        .communities
        .iter()
        .map(|(&c, m)| format!("{} ({})", v.community_name(c), m.len()))
        .collect();
    if !entries.is_empty() {
        let longest = entries.iter().map(|e| e.chars().count()).max().unwrap_or(0);
        let (w, h) = (
            longest as f64 * 5.0 + 36.0,
            entries.len() as f64 * 14.0 + 8.0,
        );
        let _ = writeln!(
            svg,
            "<rect x=\"8\" y=\"8\" width=\"{w}\" height=\"{h}\" fill=\"#2a2a4e\" fill-opacity=\"0.7\"/>"
        );
        for (row, (&c, entry)) in v.communities.keys().zip(&entries).enumerate() {
            let y = row * 14 + 14;
            let _ = writeln!(
                svg,
                "<rect x=\"14\" y=\"{y}\" width=\"14\" height=\"8\" fill=\"{}\"/><text x=\"34\" y=\"{}\" font-size=\"8\" fill=\"#ffffff\">{}</text>",
                color(c),
                y + 7,
                escape(entry)
            );
        }
    }
    svg.push_str("</svg>\n");
    // A linked graph.svg is replaced, not written through.
    write_file_atomic(out_path, svg.as_bytes(), 0o644).map_err(|e| Error::Other(e.to_string()))
}
