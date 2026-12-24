use super::*;
use crate::page::style::{Color, Underline};
use crate::snapshot_format::{fixture, record};

fn row(cols: u16, cells: Vec<Cell>) -> Row {
    Row {
        cols,
        wrap: false,
        wrap_continuation: false,
        semantic_prompt: SemanticPrompt::None,
        cells,
    }
}

fn text(c: char) -> Cell {
    Cell {
        content: Content::Codepoint(c),
        ..Cell::default()
    }
}

fn header(cols: u16, rows: u16) -> Vec<u8> {
    let mut bytes = Vec::new();
    Header {
        cap: page::Capacity::new(cols, rows),
        styles: 0,
        links: 0,
    }
    .write(&mut bytes);
    bytes
}

fn payload(words: &[u64]) -> Vec<u8> {
    let mut bytes = header(words.len() as u16, 1);
    bytes.push(0x30);
    bytes.extend((words.len() as u16).to_le_bytes());
    for word in words {
        bytes.extend(word.to_le_bytes());
    }
    bytes.extend(0u32.to_le_bytes());
    bytes
}

#[test]
fn style_wire_layout() {
    let bytes = fixture(include_str!("../testdata/style-v1.hex"));
    let style = decode_style(&mut &bytes[..]).unwrap().unwrap();
    assert_eq!(style.bg_color, Color::Palette(127));
    assert_eq!(
        style.underline_color,
        Color::Rgb(Rgb::new(0x12, 0x34, 0x56))
    );
    assert_eq!(style.flags.underline, Underline::Curly);
    assert_eq!(tables::style_bytes(style).as_slice(), bytes);
    for i in 0..8 {
        let mut one = [0; 16];
        one[12] = 1 << i;
        let f = decode_style(&mut &one[..]).unwrap().unwrap().flags;
        assert!(
            [
                f.bold,
                f.italic,
                f.faint,
                f.blink,
                f.inverse,
                f.invisible,
                f.strikethrough,
                f.overline
            ][i]
        );
    }
    for end in 0..16 {
        assert_eq!(decode_style(&mut &bytes[..end]), Err(Error::Truncated));
    }
}

#[test]
fn invalid_style_preserves_framing() {
    let valid = fixture(include_str!("../testdata/style-v1.hex"));
    for (index, value) in [(0, 3), (1, 1), (6, 1), (13, 6), (13, 8), (14, 1), (15, 1)] {
        let mut bytes = valid.repeat(2);
        bytes[index] = value;
        let mut input = &bytes[..];
        assert_eq!(decode_style(&mut input), Ok(None));
        assert_eq!(input, valid);
    }
}

#[test]
fn hyperlink_wire_layout() {
    for (hex, link) in [
        (
            include_str!("../testdata/hyperlink-implicit-v1.hex"),
            LinkKey::Implicit(0x01020304, b"uri".to_vec()),
        ),
        (
            include_str!("../testdata/hyperlink-explicit-v1.hex"),
            LinkKey::Explicit(b"id".to_vec(), b"uri".to_vec()),
        ),
    ] {
        let bytes = fixture(hex);
        let mut encoded = vec![];
        encode_link(&mut encoded, Some(&link)).unwrap();
        assert_eq!(bytes, encoded);
        assert_eq!(decode_link(&mut &bytes[..]), Ok(Some(link)));
        for end in 0..bytes.len() {
            assert_eq!(decode_link(&mut &bytes[..end]), Err(Error::Truncated));
        }
    }
}

#[test]
fn hyperlink_validation() {
    let mut out = vec![42];
    for link in [
        LinkKey::Implicit(0, vec![]),
        LinkKey::Explicit(vec![], vec![1]),
        LinkKey::Explicit(vec![1], vec![]),
    ] {
        assert!(encode_link(&mut out, Some(&link)).is_err());
        assert_eq!(out, [42]);
    }
    assert!(decode_link(&mut &[3][..]).is_err());
    assert!(tables::read_link(&mut &[0][..], true).is_err());
    for bytes in [
        &[1, 0, 0, 0, 0, 0, 0, 0, 0][..],
        &[2, 0, 0, 0, 0, 1, 0, 0, 0, 1],
        &[2, 1, 0, 0, 0, 1, 0, 0, 0, 0],
    ] {
        assert!(decode_link(&mut &bytes[..]).is_err());
        let mut input = bytes;
        assert_eq!(tables::read_link(&mut input, true), Ok(None));
        assert!(input.is_empty());
    }
}

#[test]
fn page_header_wire_layout() {
    let bytes = fixture(include_str!("../testdata/page-header-v1.hex"));
    for end in 0..bytes.len() {
        assert!(matches!(
            Header::read(&mut &bytes[..end]),
            Err(Error::Truncated)
        ));
    }
    let h = Header::read(&mut &bytes[..]).unwrap();
    assert_eq!(
        (h.cap.cols, h.cap.rows, h.styles, h.links),
        (0x102, 0x304, 0x506, 0x708)
    );
    assert_eq!(
        (
            h.cap.styles,
            h.cap.hyperlink_bytes,
            h.cap.grapheme_bytes,
            h.cap.string_bytes
        ),
        (0x90a, 0xb0c, 0xd0e0f10, 0x11121314)
    );
    let mut out = Vec::new();
    h.write(&mut out);
    assert_eq!(out, bytes);
}

#[test]
fn grid_wire_layout_decode() {
    let bytes = fixture(include_str!("../testdata/grid-v1.hex"));
    let mut page = header(3, 4);
    page.extend(&bytes);
    let rows = decode(&page, 3).unwrap();
    assert_eq!(rows[0].semantic_prompt, SemanticPrompt::Prompt);
    assert_eq!(rows[0].cells[0].content, Content::Codepoint('A'));
    assert_eq!(rows[0].cells[0].wide, Wide::Wide);
    assert!(rows[0].cells[0].protected);
    assert_eq!(rows[0].cells[0].semantic_content, SemanticContent::Prompt);
    assert_eq!(rows[0].cells[1].semantic_content, SemanticContent::Input);
    assert_eq!(rows[0].cells[2].graphemes, ['\u{301}', '\u{302}']);
    assert_eq!(rows[1].cells[0].content, Content::Palette(7));
    assert_eq!(
        rows[1].cells[1].content,
        Content::Rgb(Rgb::new(0xaa, 0xbb, 0xcc))
    );
    assert!(rows[1].wrap && rows[1].wrap_continuation);
    assert_eq!(rows[1].cells[2].wide, Wide::SpacerHead);
    assert_eq!(rows[2].cells, [text('h'), Cell::default(), text('i')]);
    assert_eq!(rows[3].cells, [text('Ж'), text('!')]);
    assert_eq!(&encode(&rows, 3).unwrap()[20..], bytes);
}

#[test]
fn compact_widths_and_trailing_blanks() {
    for (tag, ch) in [(0, 'ÿ'), (1, 'Ж'), (2, '𐀀')] {
        let bytes = encode(&[row(3, vec![text(ch), Cell::default()])], 3).unwrap();
        assert_eq!(&bytes[20..23], &[tag << 4, 1, 0]);
        assert_eq!(bytes.len(), 27 + (1 << tag));
        assert_eq!(decode(&bytes, 3).unwrap(), [row(3, vec![text(ch)])]);
    }
    let mut bytes = payload(&[65 << 2, 0]);
    assert_eq!(decode(&bytes, 2).unwrap(), [row(2, vec![text('A')])]);
    bytes[21] = 3;
    assert!(decode(&bytes, 2).is_err());
    let mut two = header(1, 1);
    two.extend([0x10, 1, 0, 0, 0xd8, 0, 0, 0, 0]);
    assert_eq!(decode(&two, 1).unwrap()[0].cells, [text('�')]);
    let mut four = header(2, 1);
    four.extend([0x20, 2, 0]);
    four.extend(((0x110000u32 << 2) | 1).to_le_bytes());
    four.extend(((0xffff07u32 << 2) | 2).to_le_bytes());
    four.extend([0; 4]);
    let cells = &decode(&four, 2).unwrap()[0].cells;
    assert_eq!(cells[0], text('�'));
    assert_eq!(cells[1].content, Content::Palette(7));
}

#[test]
fn normalize_reserved_and_incomplete_cells() {
    let mut page = payload(&[
        (1 << 42) | (65 << 2),
        66 << 2,
        (2 << 42) | (67 << 2),
        (3 << 42) | (68 << 2),
        (3 << 46) | (1 << 45) | (0xd800 << 2),
        (1 << 42) | (69 << 2),
    ]);
    page[20] |= 0xcc;
    let expected = row(6, "ABCD�E".chars().map(text).collect());
    assert_eq!(decode(&page, 6).unwrap(), std::slice::from_ref(&expected));
    for wide in [Wide::Wide, Wide::SpacerTail, Wide::SpacerHead] {
        let mut bad = expected.clone();
        bad.cells[0].wide = wide;
        assert!(encode(&[bad], 6).is_err());
    }
}

#[test]
fn grapheme_bounds_and_capacity() {
    let mut bytes = payload(&[65 << 2, 66 << 2, 67 << 2, 68 << 2, 69 << 2, 2, 0]);
    bytes[12..16].copy_from_slice(&512u32.to_le_bytes());
    bytes.truncate(bytes.len() - 4);
    bytes.extend(9u32.to_le_bytes());
    for x in [99u16, 5, 6, 0, 0, 1, 2, 3, 4] {
        bytes.extend(0u16.to_le_bytes());
        bytes.extend(x.to_le_bytes());
        bytes.extend(68u16.to_le_bytes());
        for cp in [0u32, 0xd800, 0x11_0000].into_iter().chain(0x300..0x341) {
            bytes.extend(cp.to_le_bytes());
        }
    }
    let rows = decode(&bytes, 7).unwrap();
    let expected: Vec<_> = (0x300..0x340)
        .map(|cp| char::from_u32(cp).unwrap())
        .collect();
    for cell in &rows[0].cells[..4] {
        assert_eq!(cell.graphemes, expected);
    }
    assert_eq!(rows[0].cells[4], text('E'));
    assert!(rows[0].cells[5].graphemes.is_empty());
    assert_eq!(decode(&encode(&rows, 7).unwrap(), 7).unwrap(), rows);
}

#[test]
fn sparse_page_decode() {
    let bytes = fixture(include_str!("../testdata/page-v1.hex"));
    for end in 0..bytes.len() {
        assert_eq!(decode(&bytes[..end], 3), Err(Error::Truncated), "at {end}");
    }
    let rows = decode(&bytes, 3).unwrap();
    assert!(rows[0].cells[0].style.flags.bold);
    assert_eq!(rows[0].cells[1].style.bg_color, Color::Palette(42));
    assert_eq!(
        rows[0].cells[0].link.as_deref(),
        Some(&LinkKey::Explicit(b"a".to_vec(), b"alpha".to_vec()))
    );
    assert_eq!(
        rows[0].cells[1].link.as_deref(),
        Some(&LinkKey::Implicit(0x01020304, b"beta".to_vec()))
    );
    let mut framed = Vec::new();
    record::write(&mut framed, 3, &encode(&rows, 3).unwrap()).unwrap();
    let mut input = &framed[..];
    assert_eq!(
        decode(record::expect(&mut input, 3).unwrap(), 3).unwrap(),
        rows
    );
    assert!(input.is_empty());
}

#[test]
fn empty_page_and_framing() {
    let mut framed = Vec::new();
    record::write(&mut framed, 3, &encode(&[row(1, vec![])], 1).unwrap()).unwrap();
    assert_eq!(
        framed,
        fixture(include_str!("../testdata/page-empty-record-v1.hex"))
    );
    framed.extend([42; 10]);
    let mut input = &framed[..];
    assert!(record::expect(&mut input, 2).is_err());
    record::expect(&mut input, 3).unwrap();
    assert_eq!(input, [42; 10]);
}

#[test]
fn invalid_page_layout() {
    for (cols, rows) in [(0, 1), (1, 0), (65535, 65535)] {
        assert!(matches!(
            decode(&header(cols, rows), 1),
            Err(Error::Invalid(_))
        ));
    }
    for index in [12, 16] {
        let mut bytes = header(1, 1);
        bytes[index..index + 4].fill(255);
        assert!(matches!(decode(&bytes, 1), Err(Error::Invalid(_))));
    }
}

#[test]
fn sparse_table_remapping() {
    let mut bytes = header(6, 1);
    bytes[4..8].copy_from_slice(&[7, 0, 3, 0]);
    let mut bold = [0u8; 16];
    bold[12] = 1;
    for (id, style) in [
        (42u16, bold),
        (0, bold),
        (42, [0; 16]),
        (3, [0xff; 16]),
        (9, [0; 16]),
        (2, bold),
        (7, [0; 16]),
    ] {
        bytes.extend(id.to_le_bytes());
        bytes.extend(style);
    }
    let shared = LinkKey::Implicit(3, b"example".to_vec());
    for id in [42u16, 2, 3] {
        bytes.extend(id.to_le_bytes());
        encode_link(&mut bytes, Some(&shared)).unwrap();
    }
    let words: Vec<_> = [42u64, 2, 3, 9, 0, 65535]
        .map(|id| (id << 48) | (id << 26) | (65 << 2))
        .to_vec();
    bytes.extend(&payload(&words)[20..]);
    let rows = decode(&bytes, 6).unwrap();
    let cells = &rows[0].cells;
    assert!(cells[0].style.flags.bold);
    assert_eq!(cells[1].style, cells[0].style);
    for c in &cells[2..] {
        assert!(c.style.is_default());
    }
    assert!(Arc::ptr_eq(
        cells[0].link.as_ref().unwrap(),
        cells[2].link.as_ref().unwrap()
    ));
    assert_eq!(cells[5], text('A'));
    let encoded = encode(&rows, 6).unwrap();
    assert_eq!(&encoded[4..8], &[1, 0, 1, 0]);
    assert_eq!(decode(&encoded, 6).unwrap(), rows);
}

#[test]
fn oversized_and_empty_page_links() {
    let mut bytes = header(3, 1);
    bytes[6] = 3;
    bytes[16..20].copy_from_slice(&32u32.to_le_bytes());
    bytes.extend([1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    for (id, len) in [(2u16, 2049), (3, 1)] {
        bytes.extend(id.to_le_bytes());
        encode_link(&mut bytes, Some(&LinkKey::Implicit(0, vec![1; len]))).unwrap();
    }
    bytes.extend(&payload(&[1 << 48, 2 << 48, 3 << 48])[20..]);
    let rows = decode(&bytes, 3).unwrap();
    assert!(rows[0].cells[..2].iter().all(|c| c.link.is_none()));
    assert!(rows[0].cells[2].link.is_some());
}

#[test]
fn hyperlink_capacity_and_saturation() {
    let linked = Cell {
        link: Some(Arc::new(LinkKey::Implicit(4, b"example".to_vec()))),
        ..text('x')
    };
    let max = usize::from(u16::MAX) / HyperlinkSet::item_size() * 16;
    for count in [1, 128, max + 1] {
        let cols = count as u16;
        let rows = [row(cols, vec![linked.clone(); count])];
        let bytes = encode(&rows, cols).unwrap();
        let hint = u16::from_le_bytes(bytes[10..12].try_into().unwrap());
        if count > max {
            assert_eq!(hint, u16::MAX);
        } else {
            assert!(usize::from(hint) >= count.div_ceil(16) * HyperlinkSet::item_size());
        }
        assert_eq!(decode(&bytes, cols).unwrap(), rows);
    }
}

#[test]
fn capacity_hints_respect_bitmap_word_boundaries() {
    // 22 chunks per URI: two fit per 64-chunk word, never three.
    let links: Vec<_> = (0..10)
        .map(|id| Cell {
            link: Some(Arc::new(LinkKey::Implicit(id, vec![b'x'; 700]))),
            ..text('x')
        })
        .collect();
    let rows = [row(10, links)];
    let mut bytes = encode(&rows, 10).unwrap();
    assert_eq!(decode(&bytes, 10).unwrap(), rows);
    bytes[16..20].copy_from_slice(&(4 * 64 * 32u32).to_le_bytes());
    let limited = decode(&bytes, 10).unwrap();
    assert_eq!(
        limited[0].cells.iter().filter(|c| c.link.is_some()).count(),
        8
    );

    // Five chunks per suffix: two words can only hold 24 clusters.
    let cell = Cell {
        graphemes: vec!['\u{301}'; 18],
        ..text('x')
    };
    let rows = [row(25, vec![cell; 25])];
    let mut bytes = encode(&rows, 25).unwrap();
    assert_eq!(decode(&bytes, 25).unwrap(), rows);
    bytes[12..16].copy_from_slice(&(2 * 64 * 16u32).to_le_bytes());
    let limited = decode(&bytes, 25).unwrap();
    assert_eq!(
        limited[0]
            .cells
            .iter()
            .filter(|c| !c.graphemes.is_empty())
            .count(),
        24
    );
}

#[test]
fn failed_link_releases_its_id_and_long_runs_use_the_last_word() {
    let mut packing = Packing::<32>::new(3 * 64 * 32);
    assert!(!packing.link(&LinkKey::Explicit(vec![1; 32], vec![2; 3 * 64 * 32])));
    assert!(packing.reserve(32 * 60).is_some());
    assert!(packing.reserve(32 * 132).is_some());
    assert!(packing.reserve(1).is_none());
}

#[test]
#[cfg(not(feature = "slow_runtime_safety"))]
fn restore_full_hyperlink_map() {
    let link = Arc::new(LinkKey::Implicit(1, b"https://example.org".to_vec()));
    let mut c = text('x');
    c.link = Some(link);
    let rows = vec![row(200, vec![c; 200]); 300];
    let mut budget = 64 << 20;
    let pages = native(&rows, &mut budget, false).unwrap();
    let page = pages.last().unwrap();
    let (_, last) = page.get_row_and_cell(199, usize::from(page.size.rows) - 1);
    // SAFETY: last is the in-bounds bottom-right cell of the last live page.
    assert_eq!(
        unsafe { page.hyperlink_key(last) },
        rows[0].cells[0].link.as_deref().cloned()
    );
}
