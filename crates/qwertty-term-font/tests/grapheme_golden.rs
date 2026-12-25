//! Emoji, accents, Hindi and Thai, compared with Ghostty's own shaper and rasterizer.
//!
//! `data/grapheme_golden.txt` was written by a test added to Ghostty at
//! `44d45fd82`: 24 px, the embedded font, then Apple Color Emoji. Each line has
//! the text, the cell column, the shaped offset, the glyph id, the atlas, and the
//! glyph's size and offset in pixels. A line may end with the glyph's pixels in
//! hexadecimal. The checked-in file leaves them out, because they and the glyph
//! ids depend on the versions of the fonts in macOS. To compare them too, set
//! `QWERTTY_GRAPHEME_GOLDEN` to a file written on the same Mac.

#![cfg(all(target_os = "macos", not(feature = "freetype")))]

use std::fmt::Write;

use qwertty_term_font::coretext::Face;
use qwertty_term_font::shaper::shape_clusters;
use qwertty_term_font::{AtlasKind, CodepointResolver, Collection, Grid, Metrics, Style};

#[test]
fn glyphs_match_ghostty() {
    let local = std::env::var_os("QWERTTY_GRAPHEME_GOLDEN");
    let golden = match &local {
        Some(path) => std::fs::read_to_string(path).expect("golden file"),
        None => include_str!("data/grapheme_golden.txt").to_owned(),
    };
    let face = Face::load_embedded(24.0).expect("embedded font");
    let metrics = Metrics::calc(face.face_metrics());
    let faces = Collection::new_with_default_fallbacks(face, 24.0).expect("fallbacks");
    let mut grid = Grid::new(CodepointResolver::new(faces), metrics).expect("grid");

    let mut wrong = String::new();
    let mut compared = 0;
    for line in golden.lines().filter_map(|l| l.strip_prefix("GOLDEN ")) {
        let mut fields = line.split_whitespace();
        if fields.next() == Some("cell") {
            let ours = [
                metrics.cell_width,
                metrics.cell_height,
                metrics.cell_baseline,
            ];
            let theirs: Vec<u32> = fields.map(|f| f.parse().unwrap()).collect();
            assert_eq!(ours[..], theirs, "cell size and baseline");
            continue;
        }
        let bytes = fields.next().expect("text");
        let bytes: Vec<u8> = (0..bytes.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&bytes[i..i + 2], 16).unwrap())
            .collect();
        let text = String::from_utf8(bytes).unwrap();
        let theirs: Vec<&str> = fields.collect();

        let chars: Vec<char> = text.chars().collect();
        let index = grid
            .get_index_for_cell(chars[0], &chars[1..], Style::Regular)
            .expect("a font has the cell");
        let face = grid.resolver().collection().get_face(index).expect("face");
        let run: Vec<_> = chars.iter().map(|&c| (c, 0)).collect();
        let width = if face.has_color() { 2 } else { 1 };
        let mut ours = Vec::new();
        for cell in shape_clusters(face, &run).expect("shaped") {
            let g = grid
                .render_glyph_cell(index, cell.glyph_index, chars[0] as u32, width)
                .expect("rendered");
            let (atlas, kind) = match g.atlas {
                AtlasKind::Color => (grid.color_atlas(), "emoji"),
                AtlasKind::Grayscale => (grid.atlas(), "text"),
            };
            let depth = atlas.format().depth() as usize;
            let mut pixels = String::new();
            for y in 0..g.height as usize {
                let row = (g.atlas_y as usize + y) * atlas.size() as usize;
                let start = (row + g.atlas_x as usize) * depth;
                for b in &atlas.data()[start..start + g.width as usize * depth] {
                    write!(pixels, "{b:02x}").unwrap();
                }
            }
            ours.push([
                cell.cell_x.to_string(),
                cell.x_offset.to_string(),
                cell.y_offset.to_string(),
                cell.glyph_index.to_string(),
                kind.to_owned(),
                g.width.to_string(),
                g.height.to_string(),
                g.offset_x.to_string(),
                g.offset_y.to_string(),
                pixels,
            ]);
        }
        // A cell may have several glyphs, each on its own line.
        let same = |o: &[String; 10]| {
            theirs
                .iter()
                .zip(o)
                .enumerate()
                .all(|(i, (t, o))| (i == 3 && local.is_none()) || t == o)
        };
        compared += 1;
        if !ours.iter().any(same) {
            writeln!(wrong, "{text}: Ghostty has {:?}", &theirs[..9]).unwrap();
            for o in &ours {
                let differs = theirs.get(9).map_or(0, |t| {
                    (0..t.len().min(o[9].len()))
                        .step_by(2)
                        .filter(|&i| t[i..i + 2] != o[9][i..i + 2])
                        .count()
                });
                writeln!(wrong, "  we have {:?}, {differs} bytes differ", &o[..9]).unwrap();
            }
        }
    }
    assert!(compared >= 11, "only {compared} glyphs in the golden file");
    assert!(wrong.is_empty(), "\n{wrong}");
}
