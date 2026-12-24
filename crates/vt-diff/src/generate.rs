//! Generated cases. Every case comes from its index alone, so a failure can be run again.
//!
//! Changing what a generator emits changes every count in its baseline, so add new vocabulary to
//! [`wide_case`] and refresh that baseline rather than editing [`base_case`].

use crate::case::{Case, Step};
use crate::setting::{Key, Setting};

/// A small xorshift64* generator, so that cases need no dependency.
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// Uniform in `0..n`.
    fn below(&mut self, n: u32) -> u32 {
        (self.next_u64() % n as u64) as u32
    }
    /// Small param `1..=max`.
    fn param(&mut self, max: u32) -> u32 {
        1 + self.below(max)
    }
}

/// Append one random well-defined operation to `out`, given the grid size (used
/// to bias coordinates toward — and just past — the edges).
fn base_op(rng: &mut Rng, out: &mut Vec<u8>, cols: u16, rows: u16) {
    // Weighted by the roll below; printing dominates so the grid fills.
    match rng.below(168) {
        // --- printing (0..40): mostly ASCII, some wide/combining UTF-8 ---
        0..=33 => {
            let c = 0x21 + rng.below(0x5e) as u8; // printable ASCII
            out.push(c);
        }
        34..=37 => {
            // A 2-byte UTF-8 letter (é) and a wide CJK char, to exercise width.
            out.extend_from_slice(if rng.below(2) == 0 {
                "é".as_bytes()
            } else {
                "世".as_bytes()
            });
        }
        38..=39 => out.push(b' '),
        // --- C0 movement ---
        40..=43 => out.push(b'\r'),
        44..=47 => out.push(b'\n'),
        48..=49 => out.push(0x08), // BS
        50..=51 => out.push(0x09), // HT
        // --- cursor positioning (bias just past the edges to test clamping) ---
        52..=57 => {
            let r = rng.param(rows as u32 + 2);
            let c = rng.param(cols as u32 + 2);
            out.extend_from_slice(format!("\x1b[{r};{c}H").as_bytes());
        }
        58..=61 => {
            let n = rng.param(8);
            let dir = b"ABCD"[rng.below(4) as usize];
            out.extend_from_slice(format!("\x1b[{n}").as_bytes());
            out.push(dir);
        }
        62..=63 => {
            out.extend_from_slice(format!("\x1b[{}G", rng.param(cols as u32 + 2)).as_bytes())
        }
        64..=65 => {
            out.extend_from_slice(format!("\x1b[{}d", rng.param(rows as u32 + 2)).as_bytes())
        }
        // --- erase ---
        66..=68 => out.extend_from_slice(format!("\x1b[{}J", rng.below(3)).as_bytes()),
        69..=71 => out.extend_from_slice(format!("\x1b[{}K", rng.below(3)).as_bytes()),
        72..=73 => out.extend_from_slice(format!("\x1b[{}X", rng.param(cols as u32)).as_bytes()),
        // --- insert/delete ---
        74 => out.extend_from_slice(format!("\x1b[{}L", rng.param(4)).as_bytes()),
        75 => out.extend_from_slice(format!("\x1b[{}M", rng.param(4)).as_bytes()),
        76 => out.extend_from_slice(format!("\x1b[{}@", rng.param(4)).as_bytes()),
        77 => out.extend_from_slice(format!("\x1b[{}P", rng.param(4)).as_bytes()),
        // --- scroll region + origin/autowrap/insert modes ---
        78..=80 => {
            let t = rng.param(rows as u32);
            let b = rng.param(rows as u32);
            out.extend_from_slice(format!("\x1b[{t};{b}r").as_bytes());
        }
        81 => out.extend_from_slice(b"\x1b[?7h"), // autowrap on
        82 => out.extend_from_slice(b"\x1b[?7l"), // autowrap off
        83 => out.extend_from_slice(b"\x1b[?6h"), // origin on
        84 => out.extend_from_slice(b"\x1b[?6l"), // origin off
        85 => out.extend_from_slice(b"\x1b[4h"),  // insert mode on
        86 => out.extend_from_slice(b"\x1b[4l"),  // insert mode off
        // --- ESC single-byte movers + tab control ---
        87..=88 => out.extend_from_slice(b"\x1bM"), // RI
        89..=90 => out.extend_from_slice(b"\x1bD"), // IND
        91 => out.extend_from_slice(b"\x1bE"),      // NEL
        92 => out.extend_from_slice(b"\x1bH"),      // HTS
        93 => out.extend_from_slice(format!("\x1b[{}g", 3 * rng.below(2)).as_bytes()), // TBC 0/3
        // --- REP (repeat previous printable) ---
        94..=95 => out.extend_from_slice(format!("\x1b[{}b", rng.param(6)).as_bytes()),
        // --- alt screen enter/leave (well-defined) ---
        96 => out.extend_from_slice(b"\x1b[?1049h"),
        97 => out.extend_from_slice(b"\x1b[?1049l"),
        // --- DECSC / DECRC: save + restore cursor (ESC 7 / ESC 8) ---
        98..=99 => out.extend_from_slice(b"\x1b7"),
        100..=101 => out.extend_from_slice(b"\x1b8"),
        // --- SU / SD: scroll the region up / down ---
        102..=103 => out.extend_from_slice(format!("\x1b[{}S", rng.param(4)).as_bytes()),
        104..=105 => out.extend_from_slice(format!("\x1b[{}T", rng.param(4)).as_bytes()),
        // --- DECSLRM left/right margins (+ DECLRMM mode 69 enable/disable) ---
        106 => out.extend_from_slice(b"\x1b[?69h"),
        107 => out.extend_from_slice(b"\x1b[?69l"),
        108..=109 => {
            let l = rng.param(cols as u32);
            let r = rng.param(cols as u32);
            out.extend_from_slice(format!("\x1b[{l};{r}s").as_bytes());
        }
        // --- DECALN: fill the screen with 'E' (ESC # 8) ---
        110 => out.extend_from_slice(b"\x1b#8"),
        // --- reverse-wraparound mode 45 ---
        111 => out.extend_from_slice(b"\x1b[?45h"),
        112 => out.extend_from_slice(b"\x1b[?45l"),
        // --- resets: DECSTR (soft, CSI ! p) / RIS (hard, ESC c) ---
        113 => out.extend_from_slice(b"\x1b[!p"),
        114 => out.extend_from_slice(b"\x1bc"),
        // --- charset designation + shift: DEC special graphics (line drawing) ---
        120 => out.extend_from_slice(b"\x1b(0"), // G0 = DEC special graphics
        121 => out.extend_from_slice(b"\x1b(B"), // G0 = ASCII
        122 => out.extend_from_slice(b"\x1b)0"), // G1 = DEC special graphics
        123 => out.push(0x0e),                   // SO: invoke G1 into GL
        124 => out.push(0x0f),                   // SI: invoke G0 into GL
        // --- DECSCA protected attribute (gates selective erase) ---
        125 => out.extend_from_slice(b"\x1b[1\"q"), // protect on
        126 => out.extend_from_slice(b"\x1b[0\"q"), // protect off
        // --- DECSED / DECSEL: selective erase display / line (respect protect) ---
        127..=128 => out.extend_from_slice(format!("\x1b[?{}J", rng.below(3)).as_bytes()),
        129..=130 => out.extend_from_slice(format!("\x1b[?{}K", rng.below(3)).as_bytes()),
        // --- rectangular area ops: DECERA (erase) / DECFRA (fill) ---
        131..=132 => {
            let t = rng.param(rows as u32);
            let l = rng.param(cols as u32);
            let b = rng.param(rows as u32);
            let r = rng.param(cols as u32);
            out.extend_from_slice(format!("\x1b[{t};{l};{b};{r}$z").as_bytes()); // DECERA
        }
        133..=134 => {
            let ch = 0x41 + rng.below(26); // fill glyph 'A'..'Z'
            let t = rng.param(rows as u32);
            let l = rng.param(cols as u32);
            let b = rng.param(rows as u32);
            let r = rng.param(cols as u32);
            out.extend_from_slice(format!("\x1b[{ch};{t};{l};{b};{r}$x").as_bytes()); // DECFRA
        }
        // --- DECIC / DECDC: insert / delete column at the cursor ---
        135 => out.extend_from_slice(format!("\x1b[{}'}}", rng.param(3)).as_bytes()),
        136 => out.extend_from_slice(format!("\x1b[{}'~", rng.param(3)).as_bytes()),
        // --- mouse tracking modes (mouse_tracking state; reports not compared) ---
        137 => out.extend_from_slice(b"\x1b[?9h"), // X10
        138 => out.extend_from_slice(b"\x1b[?1000h"), // normal
        139 => out.extend_from_slice(b"\x1b[?1002h"), // button-event
        140 => out.extend_from_slice(b"\x1b[?1003h"), // any-event
        141 => out.extend_from_slice(b"\x1b[?1000l"), // disable (normal)
        142 => out.extend_from_slice(b"\x1b[?1003l"), // disable (any-event)
        // --- richer SGR to exercise the styled diff: italic/dim/strike/
        //     overline, 256-color and truecolor fg/bg ---
        115..=119 => {
            let choices: [&[u8]; 8] = [
                b"\x1b[3m",
                b"\x1b[2m",
                b"\x1b[9m",
                b"\x1b[53m",
                b"\x1b[38;5;200m",
                b"\x1b[48;5;24m",
                b"\x1b[38;2;10;20;30m",
                b"\x1b[48;2;90;10;70m",
            ];
            out.extend_from_slice(choices[rng.below(8) as usize]);
        }
        // --- SGR (parser exercise; base attributes) ---
        _ => {
            let n = [0u32, 1, 4, 7, 30, 31, 37, 40, 44, 47][rng.below(10) as usize];
            out.extend_from_slice(format!("\x1b[{n}m").as_bytes());
        }
    }
}

fn seed(index: u32) -> u64 {
    0x9E37_79B9_7F4A_7C15u64
        .wrapping_mul(u64::from(index) + 1)
        .wrapping_add(0xD1B5)
}

/// Case `index` of the original sweep: one short stream on a small grid without scrollback.
pub fn base_case(index: u32) -> Case {
    const GRIDS: [(u16, u16); 5] = [(8, 4), (10, 6), (20, 5), (16, 8), (5, 3)];
    let (cols, rows) = GRIDS[index as usize % GRIDS.len()];
    let mut rng = Rng::new(seed(index));
    let op_count = 8 + rng.below(48);
    let steps = (0..op_count)
        .map(|_| {
            let mut bytes = Vec::new();
            base_op(&mut rng, &mut bytes, cols, rows);
            Step::Feed(bytes)
        })
        .collect();
    Case {
        cols,
        rows,
        scrollback: 0,
        steps,
    }
}

/// Case `index` of the wide sweep: the original vocabulary plus queries, OSC, graphemes, images,
/// modes, scrollback, and resizes between writes.
pub fn wide_case(index: u32) -> Case {
    const GRIDS: [(u16, u16); 6] = [(8, 4), (10, 6), (20, 5), (40, 12), (5, 3), (80, 24)];
    let mut rng = Rng::new(seed(index) ^ 0x51DE_CA5E);
    let (mut cols, mut rows) = GRIDS[index as usize % GRIDS.len()];
    let scrollback = [0, 10_000, 10_000_000][rng.below(3) as usize];
    let mut case = Case {
        cols,
        rows,
        scrollback,
        steps: Vec::new(),
    };
    for _ in 0..8 + rng.below(80) {
        let mut bytes = Vec::new();
        match rng.below(100) {
            0..=59 => base_op(&mut rng, &mut bytes, cols, rows),
            60..=95 => wide_op(&mut rng, &mut bytes, cols, rows),
            _ => {
                cols = 1 + rng.below(2 * u32::from(case.cols)) as u16;
                rows = 1 + rng.below(2 * u32::from(case.rows)) as u16;
                case.steps.push(Step::Resize(cols, rows));
                continue;
            }
        }
        case.steps.push(Step::Feed(bytes));
    }
    case
}

/// Case `index` of the options sweep: a wide case with options changed between its writes, and
/// resets, checksum queries and output that depend on them.
pub fn option_case(index: u32) -> Case {
    let mut rng = Rng::new(seed(index) ^ 0x0971_0125);
    let mut case = wide_case(index ^ 0x4000_0000);
    let mut steps = Vec::new();
    for step in std::mem::take(&mut case.steps) {
        match rng.below(10) {
            0..=2 => {
                let key = pick(&mut rng, Key::ALL);
                let value = (rng.below(6) > 0).then(|| pick(&mut rng, key.samples()));
                steps.push(Step::Set(Setting { key, value }));
            }
            3 => {
                let text = pick(
                    &mut rng,
                    &[
                        "\x1bc",
                        "\x1b[!p",
                        "\x1b[1;1;1;1;9;9*y",
                        "\x1b[1;1;1;1;9;9*y",
                        "\x1b[3#y",
                        "a\r\nb\r\nc\r\nd\r\ne\r\n",
                    ],
                );
                steps.push(Step::Feed(text.into()));
            }
            _ => {}
        }
        steps.push(step);
    }
    case.steps = steps;
    case
}

fn pick<T: Copy>(rng: &mut Rng, items: &[T]) -> T {
    items[rng.below(items.len() as u32) as usize]
}

/// Case `index` of the history sweep: enough lines to fill every page that the limit allows, at
/// each width in turn. How many rows then remain depends on the exact size of a page, and lines
/// with styles, links or clusters make a page hold fewer.
pub fn history_case(index: u32) -> Case {
    let mut rng = Rng::new(seed(index) ^ 0x4157_0000);
    let rng = &mut rng;
    let cols = 1 + (index % 250) as u16;
    let rows = 1 + rng.below(40) as u16;
    let kind = index / 250 % 5;
    // At least two pages are always kept, so the smallest limits all mean that.
    let limit = pick(rng, &[1, 10_000, 10_000, 600_000, 1_100_000]);
    let pages = if limit < 600_000 { 3 } else { 5 };
    let lines = (pages * 32_000 / (u32::from(cols) + 1)).min(12_000);
    let mut out = Vec::new();
    for i in 0..lines {
        let text = match kind {
            0 => "same text here".to_string(),
            1 => format!(
                "{i} \x1b[38;2;{};{};3mown style\x1b[m",
                i % 256,
                i / 256 % 256
            ),
            2 => format!(
                "\x1b]8;;http://example.com/{}\x1b\\link\x1b]8;;\x1b\\",
                i % 700
            ),
            3 => format!("{i} e\u{301}\u{302} \u{1f469}\u{200d}\u{1f4bb} 世界"),
            _ => format!("{i} {}", "wraps ".repeat(rng.below(60) as usize)),
        };
        out.extend_from_slice(text.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    let mut steps = vec![Step::Feed(out)];
    if index.is_multiple_of(4) {
        // One page at a time, until well after everything is compressed.
        steps.extend((0..16).map(|_| Step::Compress { full: false }));
    }
    Case {
        cols,
        rows,
        scrollback: limit,
        steps,
    }
}

/// Base64 of a simple TrueType outline, now and then with a mistake in it.
fn outline(rng: &mut Rng) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let contours = rng.below(4) as u16;
    let mut data = contours.to_be_bytes().to_vec();
    data.extend((0..8).map(|_| rng.below(256) as u8));
    let mut points = 0;
    for _ in 0..contours {
        points += 1 + rng.below(5) as u16;
        data.extend((points - 1).to_be_bytes());
    }
    data.extend([0, 0]);
    // X and Y each take no, one or two bytes per point, depending on its flags.
    let (mut left, mut coordinates) = (u32::from(points), 0);
    while left > 0 {
        let flag = rng.below(64) as u8;
        let repeated = if flag & 8 != 0 { rng.below(left) } else { 0 };
        data.push(flag);
        if flag & 8 != 0 {
            data.push(repeated as u8);
        }
        let size = |short: u8, same: u8| match (flag & short != 0, flag & same != 0) {
            (true, _) => 1,
            (false, true) => 0,
            (false, false) => 2,
        };
        coordinates += (size(2, 16) + size(4, 32)) * (1 + repeated);
        left -= 1 + repeated;
    }
    data.extend((0..coordinates).map(|_| rng.below(256) as u8));
    match rng.below(12) {
        0 => data.truncate(rng.below(data.len() as u32 + 1) as usize),
        1 => {
            let at = rng.below(data.len() as u32) as usize;
            data[at] = rng.below(256) as u8;
        }
        2 => data[0] = 0xff,
        3 => data.push(0),
        _ => {}
    }
    let mut text = String::new();
    for chunk in data.chunks(3) {
        let bits = (0..3).fold(0, |bits, i| {
            bits << 8 | u32::from(chunk.get(i).copied().unwrap_or(0))
        });
        for i in 0..4 {
            text.push(if i <= chunk.len() {
                char::from(ALPHABET[(bits >> (18 - 6 * i) & 63) as usize])
            } else {
                '='
            });
        }
    }
    match rng.below(20) {
        0 => text.truncate(text.trim_end_matches('=').len()),
        1 => text.insert(rng.below(text.len() as u32 + 1) as usize, '!'),
        _ => {}
    }
    text
}

/// One glyph protocol command.
fn glyph_op(rng: &mut Rng) -> Vec<u8> {
    const CODEPOINTS: [&str; 20] = [
        "e000", "e000", "e0a0", "E0A0", "f8ff", "f0000", "ffffd", "100000", "10fffd", "+e0a0",
        "e_0a0", "41", "dfff", "f900", "ffffe", "10fffe", "-0", "1fffff", "200000", "oops",
    ];
    const OPTIONS: [&str; 44] = [
        "reply=0",
        "reply=1",
        "reply=2",
        "reply=3",
        "reply=",
        "fmt=glyf",
        "fmt=colrv0",
        "fmt=",
        "upm=1000",
        "upm=0",
        "upm=x",
        "upm=4294967296",
        "aw=600",
        "aw=0",
        "aw=-1",
        "lh=1_200",
        "lh=0",
        "width=1",
        "width=2",
        "width=3",
        "size=height",
        "size=advance",
        "size=contain",
        "size=cover",
        "size=stretch",
        "size=none",
        "align=start,end",
        "align=center",
        "align=end,baseline",
        "align=baseline,start",
        "align=start,end,end",
        "align=",
        "pad=0,0,0,0",
        "pad=0.1,.2,0.3,1e-1",
        "pad=0.5,0,0.5,0",
        "pad=0,0,0",
        "pad=0,0,0,0,0",
        "pad=-1,0,0,0",
        "pad=nan,0,0,0",
        "pad=1.5,0,0,0",
        "cp=e001",
        "unknown=1",
        "",
        "x",
    ];
    let cp = pick(rng, &CODEPOINTS);
    let mut out = match rng.below(12) {
        0 => "s".to_string(),
        1..=3 => format!("q;cp={cp}"),
        4 => pick(
            rng,
            &[
                "c", "c;", "c;cp", "c;x=1", "q", "q;", "r", "r;", "x", "sx", "",
            ],
        )
        .into(),
        5 => format!("c;cp={cp}"),
        _ => {
            let mut out = format!("r;cp={cp}");
            for _ in 0..rng.below(4) {
                out.push(';');
                out.push_str(pick(rng, &OPTIONS));
            }
            out.push(';');
            out + &outline(rng)
        }
    };
    if !out.starts_with('r') && rng.below(6) == 0 {
        out.push(';');
        out.push_str(pick(rng, &OPTIONS));
    }
    let start = pick(
        rng,
        &[
            "\x1b_25a1;",
            "\x1b_25a1;",
            "\x1b_25a1;",
            "\x1b_25A1;",
            "\x1b_25a1",
        ],
    );
    let start = if rng.below(8) > 0 {
        "\x1b_25a1;"
    } else {
        start
    };
    let end = pick(
        rng,
        &["\x1b\\", "\x1b\\", "\x1b\\", "\x1b\\", "\x18", "\x07\x1b\\"],
    );
    format!("{start}{out}{end}").into_bytes()
}

/// Case `index` of the glyph sweep: registrations and queries between other output, with text that
/// uses the glyphs, resets, and the protocol turned off and on.
pub fn glyph_case(index: u32) -> Case {
    let mut rng = Rng::new(seed(index) ^ 0x0025_a100);
    let rng = &mut rng;
    let on = |value| {
        Step::Set(Setting {
            key: Key::GlyphProtocol,
            value,
        })
    };
    let mut case = wide_case(index ^ 0x2000_0000);
    let mut steps = Vec::new();
    if rng.below(12) > 0 {
        steps.push(on(Some(1)));
    }
    for step in std::mem::take(&mut case.steps) {
        for _ in 0..rng.below(4) {
            match rng.below(16) {
                0 => {
                    let key = pick(
                        rng,
                        &[Key::GlyphProtocol, Key::GlyphProtocol, Key::ApcMaxBytes],
                    );
                    let value = (rng.below(4) > 0).then(|| pick(rng, key.samples()));
                    steps.push(Step::Set(Setting { key, value }));
                }
                1 => steps.push(Step::Feed(
                    pick(rng, &["\x1bc", "\x1b[!p", "\x1b[?1049h", "\x1b[?1049l"]).into(),
                )),
                2..=4 => steps.push(Step::Feed("a\u{e000}\u{e0a0}\u{f0000}b".into())),
                5 => {
                    // The protocol is switched in the middle of a command.
                    let mut first = glyph_op(rng);
                    let rest = first.split_off(rng.below(first.len() as u32) as usize);
                    let value = Some(u64::from(rng.below(2)));
                    steps.extend([Step::Feed(first), on(value), Step::Feed(rest)]);
                }
                _ => steps.push(Step::Feed(glyph_op(rng))),
            }
        }
        steps.push(step);
    }
    case.steps = steps;
    case
}

/// Append one operation that the original vocabulary does not have.
fn wide_op(rng: &mut Rng, out: &mut Vec<u8>, cols: u16, rows: u16) {
    const MODES: [u32; 32] = [
        1, 3, 4, 5, 6, 7, 8, 9, 12, 25, 40, 45, 47, 66, 67, 69, 1000, 1002, 1003, 1004, 1005, 1006,
        1007, 1015, 1016, 1045, 1047, 1048, 2004, 2027, 2048, 9001,
    ];
    let text = match rng.below(40) {
        // A run of text long enough to wrap, and lines that push rows into scrollback.
        0..=3 => {
            let n = rng.param(2 * u32::from(cols)) as usize;
            "the quick brown fox jumps over the lazy dog "
                .chars()
                .cycle()
                .skip(rng.below(40) as usize)
                .take(n)
                .collect()
        }
        4..=5 => "line\r\n".repeat(rng.param(u32::from(rows)) as usize),
        // Grapheme clusters: combining marks, joined emoji, flags, variation selectors, Indic.
        6..=9 => pick(
            rng,
            &[
                "e\u{301}",
                "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
                "\u{1F1FA}\u{1F1F8}",
                "\u{2764}\u{FE0F}",
                "\u{2764}\u{FE0E}",
                "\u{1F44D}\u{1F3FD}",
                "\u{0915}\u{094D}\u{0937}",
                "\u{200B}",
                "\u{AD}",
                "\u{1100}\u{1161}\u{11A8}",
                "\u{E0B0}",
                "\u{FF21}",
            ],
        )
        .to_string(),
        10 => "\x1b[?2027h".to_string(),
        // Modes: set, reset, save, restore, query.
        11..=14 => {
            let end = pick(rng, &["h", "l", "h", "l", "s", "r", "$p"]);
            format!("\x1b[?{}{end}", pick(rng, &MODES))
        }
        15 => {
            let mode = pick(rng, &[2, 4, 12, 20]);
            format!("\x1b[{mode}{}", pick(rng, &["h", "l", "$p"]))
        }
        // Queries.
        16..=18 => pick(
            rng,
            &[
                "\x1b[c",
                "\x1b[>c",
                "\x1b[=c",
                "\x1b[5n",
                "\x1b[6n",
                "\x1b[?6n",
                "\x1b[?996n",
                "\x1b[?u",
                "\x1b[?4m",
                "\x1b[>q",
                "\x1bP$qm\x1b\\",
                "\x1bP$qr\x1b\\",
                "\x1bP$qs\x1b\\",
                "\x1bP$q q\x1b\\",
                "\x1bP$q>4m\x1b\\",
                "\x1bP+q544e;616d\x1b\\",
                "\x1b]10;?\x1b\\",
                "\x1b]11;?\x07",
                "\x1b]4;1;?\x07",
                "\x1b[14t",
                "\x1b[18t",
                "\x1b[21t",
                "\x1b[1;1;1;1;2;2*y",
            ],
        )
        .to_string(),
        // Colors.
        19..=20 => pick(
            rng,
            &[
                "\x1b]4;1;#123456\x07",
                "\x1b]104;1\x07",
                "\x1b]104\x07",
                "\x1b]10;rgb:12/34/56\x07",
                "\x1b]11;red\x1b\\",
                "\x1b]12;#abc\x07",
                "\x1b]110\x07",
                "\x1b]111\x07",
                "\x1b]112\x07",
                "\x1b]21;foreground=#fff;cursor=?\x1b\\",
            ],
        )
        .to_string(),
        // Hyperlinks.
        21..=22 => pick(
            rng,
            &[
                "\x1b]8;;http://a\x1b\\",
                "\x1b]8;id=x;http://b\x1b\\",
                "\x1b]8;id=x;http://a\x07",
                "\x1b]8;;\x1b\\",
                "\x1b]8;;\x1b\\",
            ],
        )
        .to_string(),
        // Shell integration.
        23..=24 => pick(
            rng,
            &[
                "\x1b]133;A\x07",
                "\x1b]133;A;k=s\x07",
                "\x1b]133;B\x07",
                "\x1b]133;C\x07",
                "\x1b]133;D;0\x07",
                "\x1b]133;P;k=c\x07",
            ],
        )
        .to_string(),
        // Title, directory, pointer shape.
        25 => pick(
            rng,
            &[
                "\x1b]0;title\x07",
                "\x1b]2;\x07",
                "\x1b]7;file:///tmp\x07",
                "\x1b]22;pointer\x07",
                "\x1b[22;0t",
                "\x1b[23;0t",
            ],
        )
        .to_string(),
        // Keyboard protocols and cursor shape.
        26..=27 => {
            let n = rng.below(33);
            match rng.below(5) {
                0 => format!("\x1b[>{n}u"),
                1 => format!("\x1b[<{}u", rng.below(3)),
                2 => format!("\x1b[={n};{}u", rng.param(3)),
                3 => format!("\x1b[>4;{}m", rng.below(3)),
                _ => format!("\x1b[{} q", rng.below(7)),
            }
        }
        // SGR that the original vocabulary does not have.
        28..=32 => pick(
            rng,
            &[
                "\x1b[4:3m",
                "\x1b[4:5m",
                "\x1b[21m",
                "\x1b[24m",
                "\x1b[22m",
                "\x1b[27m",
                "\x1b[39m",
                "\x1b[49m",
                "\x1b[58;2;1;2;3m",
                "\x1b[58:5:9m",
                "\x1b[59m",
                "\x1b[5;8m",
                "\x1b[38:2::1:2:3;1m",
                "\x1b[91;102m",
                "\x1b[;m",
                "\x1b[38;5m",
            ],
        )
        .to_string(),
        // Kitty graphics, with and without a placement.
        33..=35 => {
            let id = rng.param(3);
            let z = pick(rng, &[-1, 0, 5]);
            match rng.below(8) {
                0..=1 => format!("\x1b_Ga=T,f=24,s=1,v=1,i={id},z={z};AAAA\x1b\\"),
                2 => format!("\x1b_Ga=t,f=32,s=1,v=1,i={id};AAAAAA==\x1b\\"),
                3 => format!("\x1b_Ga=p,i={id},p={},c=2,r=2\x1b\\", rng.below(3)),
                4 => format!("\x1b_Ga=p,i={id},U=1,c=2,r=1\x1b\\"),
                5 => format!("\x1b_Ga=d,d={}\x1b\\", pick(rng, &["a", "A", "c", "C"])),
                6 => format!("\x1b_Ga=d,d=i,i={id}\x1b\\"),
                _ => "\u{10EEEE}\u{0305}\u{0305}".to_string(),
            }
        }
        // Erase scrollback, and scroll the cursor's line up to the top.
        36 => pick(rng, &["\x1b[3J", "\x1b[22J", "\x1b[2J"]).to_string(),
        37 => pick(rng, &["\x1b[?5W", "\x1b[W", "\x1b[2I", "\x1b[Z"]).to_string(),
        // Malformed and interrupted sequences.
        38 => pick(
            rng,
            &[
                "\x1b[1;2\x18",
                "\x1b[1\x1b[2C",
                "\x1b]2;x\x1b[C",
                "\x1b[?1;2$",
                "\x1b[99999999C",
                "\x1b[1:2H",
                "\x1b[<1;2",
                "\x1bPabc\x1b\\",
                "\x1b(A",
                "\x1b*0",
                "\x1bN",
            ],
        )
        .to_string(),
        _ => {
            out.extend_from_slice(pick(
                rng,
                &[
                    b"\xe4\xb8".as_slice(),
                    b"\xff",
                    b"\xc3",
                    b"\x9b2C",
                    b"\x00",
                    b"\x7f",
                    b"\x84",
                ],
            ));
            return;
        }
    };
    out.extend_from_slice(text.as_bytes());
}

/// A command for images 1 to 3, some with animation frames.
#[cfg(feature = "reference")]
fn image_op(rng: &mut Rng) -> String {
    let id = rng.param(3);
    let pixel = pick(rng, &["AAAAAA==", "/////w==", "AQIDBA=="]);
    let text = match rng.below(12) {
        0..=3 => format!(
            "a=T,f=32,s=1,v=1,i={id},p={},c=2,r=2,q=1;{pixel}",
            rng.below(3)
        ),
        4 => format!("a=t,f=32,s=1,v=1,i={id};{pixel}"),
        5 => format!("a=T,f=24,s=1,v=1,i={id},U=1,c=2,r=1;AQID"),
        6..=7 => format!("a=f,f=32,s=1,v=1,i={id},z={};{pixel}", rng.below(80)),
        8 => format!("a=a,i={id},s={},c={}", rng.param(3), rng.below(4)),
        9 => format!("a=p,i={id},p={},C=1,H=1,V=1", rng.below(4)),
        10 => format!("a=d,d={},i={id}", pick(rng, &["i", "I"])),
        _ => format!("a=t,f=32,s=1,v=1,i={id},m=1;{}", &pixel[..4]),
    };
    format!("\x1b_G{text}\x1b\\")
}

/// Case `index` of the restore sweep: a terminal with history and images, a snapshot of it from one
/// engine or the other, and then output, resizes, new images and compression while it is restored.
#[cfg(feature = "reference")]
pub fn restore_case(index: u32) -> Case {
    use crate::case::{Engine, Restore};
    let mut rng = Rng::new(seed(index) ^ 0x5A4E_D000);
    let rng = &mut rng;
    let mut case = wide_case(index ^ 0x2000_0000);
    let (mut cols, mut rows) = (case.cols, case.rows);
    for step in &case.steps {
        if let Step::Resize(c, r) = step {
            (cols, rows) = (*c, *r);
        }
    }
    if rng.below(3) > 0 {
        // Several pages of history, with images in it.
        // Far above what this fills. 1.1.0 makes larger pages than the Rust engine when it restores,
        // so near the limit it drops history that the Rust engine keeps.
        case.scrollback = 10_000_000;
        for part in 0..rng.param(4) {
            let mut out = image_op(rng).into_bytes();
            for i in 0..rng.param(700) {
                let text = match rng.below(12) {
                    0 => format!("\x1b[3{}m{part} {i}\x1b[m", i % 8),
                    1 => format!(
                        "\x1b]8;;http://example.com/{}\x1b\\link\x1b]8;;\x1b\\",
                        i % 9
                    ),
                    2 => "e\u{301}\u{302} 世界".to_string(),
                    3 => "wraps ".repeat(rng.below(30) as usize),
                    _ => format!("line {part} {i}"),
                };
                out.extend_from_slice(text.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            let at = rng.below(case.steps.len() as u32 + 1) as usize;
            case.steps.insert(at, Step::Feed(out));
        }
    }
    for _ in 0..rng.below(4) {
        case.steps.push(Step::Feed(image_op(rng).into()));
    }
    if rng.below(5) == 0 {
        case.steps.push(Step::Compress { full: true });
    }
    if rng.below(3) == 0 {
        // Input that stops partway.
        let cut = pick(
            rng,
            &[
                "\x1b",
                "\x1b[3",
                "\x1b[1;31",
                "\x1b]2;ti",
                "\x1bP$q",
                "\x1b_Ga=q,i=1;AA",
                "\u{e7}",
                "é\x1b]8;;http",
            ],
        );
        let cut = match cut {
            "\u{e7}" => b"\xe4\xb8".to_vec(),
            text => text.into(),
        };
        case.steps.push(Step::Feed(cut));
    }
    let bytes = if index.is_multiple_of(2) {
        crate::ReferenceTerminal::save(&case)
    } else {
        crate::RustTerminal::save(&case)
    };
    let live = rng.below(5) > 0;
    case.steps.push(Step::Restore(Restore {
        bytes: bytes.into(),
        live,
        compress: live && rng.below(4) == 0,
    }));
    if live && index % 4 == 1 {
        // Place every image again before its older placement comes with the history.
        for (id, placement) in [(1, 1), (1, 2), (2, 1), (2, 2), (3, 1), (3, 2)] {
            let text = format!("\x1b_Ga=p,i={id},p={placement},C=1,q=2\x1b\\");
            case.steps.push(Step::Feed(text.into()));
        }
    }
    for _ in 0..rng.below(24) {
        let step = match rng.below(40) {
            0..=13 => Step::Advance(1 + rng.below(3) / 2),
            14..=15 => {
                rows = 1 + rng.below(2 * u32::from(case.rows)) as u16;
                if rng.below(3) == 0 {
                    cols = 1 + rng.below(2 * u32::from(case.cols)) as u16;
                }
                Step::Resize(cols, rows)
            }
            16..=20 => Step::Feed(image_op(rng).into()),
            21 => Step::Feed(
                pick(
                    rng,
                    &["\x1bc", "\x1b[3J", "\x1b[2J", "\x1b[?1049h", "\x1b[?1049l"],
                )
                .into(),
            ),
            22 => Step::Compress {
                full: rng.below(2) == 0,
            },
            23..=24 => Step::Feed("more\r\n".repeat(rng.param(300) as usize).into()),
            n => {
                let mut out = Vec::new();
                if n < 33 {
                    base_op(rng, &mut out, cols, rows);
                } else {
                    wide_op(rng, &mut out, cols, rows);
                }
                Step::Feed(out)
            }
        };
        case.steps.push(step);
    }
    if rng.below(4) > 0 {
        case.steps.push(Step::Advance(u32::MAX));
    }
    case.steps.push(Step::Feed("mZ界\r\nmore\x1b[m!".into()));
    case
}

/// `case` with every write broken at random points, which must not change the result.
pub fn split_writes(case: &Case, index: u32) -> Case {
    let mut rng = Rng::new(seed(index) ^ 0xB17E);
    let mut steps = Vec::new();
    for step in &case.steps {
        match step {
            Step::Feed(bytes) => {
                let mut rest = bytes.as_slice();
                while !rest.is_empty() {
                    let (now, later) = rest.split_at(rng.param(rest.len() as u32) as usize);
                    steps.push(Step::Feed(now.to_vec()));
                    rest = later;
                }
            }
            other => steps.push(other.clone()),
        }
    }
    Case {
        steps,
        ..case.clone()
    }
}

/// `case` with neighboring writes joined, so that the parser sees long runs at once.
pub fn join_writes(case: &Case) -> Case {
    let mut steps: Vec<Step> = Vec::new();
    for step in &case.steps {
        match (steps.last_mut(), step) {
            (Some(Step::Feed(last)), Step::Feed(bytes)) => last.extend_from_slice(bytes),
            _ => steps.push(step.clone()),
        }
    }
    Case {
        steps,
        ..case.clone()
    }
}

/// What a shrunk case does, with numbers removed, so that cases with one cause group together.
pub fn signature(case: &Case) -> String {
    let mut names: Vec<String> = case
        .steps
        .iter()
        .map(|step| match step {
            Step::Resize(..) => "resize".to_string(),
            Step::Set(setting) => setting.key.name().to_string(),
            Step::Restore(restore) => format!("restore{}", if restore.live { " live" } else { "" }),
            Step::Advance(_) => "advance".to_string(),
            Step::Compress { .. } => "compress".to_string(),
            Step::Feed(bytes) => {
                let text = crate::encode_escaped_stream(bytes);
                if !text.starts_with('\\') {
                    return if text.is_ascii() { "text" } else { "wide text" }.to_string();
                }
                let mut name = String::new();
                for ch in text.chars().take(24) {
                    let ch = if ch.is_ascii_digit() { '#' } else { ch };
                    if !(ch == '#' && name.ends_with('#')) {
                        name.push(ch);
                    }
                }
                name
            }
        })
        .collect();
    names.dedup();
    names.join("  ")
}

/// `case` with one step per escape sequence or run of text, so that it can be shrunk.
pub fn split_sequences(case: &Case) -> Case {
    let mut steps = Vec::new();
    for step in &case.steps {
        let Step::Feed(bytes) = step else {
            steps.push(step.clone());
            continue;
        };
        let mut start = 0;
        for i in 1..bytes.len() {
            let after_final = bytes[start] == 0x1b
                && i - start >= 2
                && bytes[start + 1] == b'['
                && (i - start > 2 && (0x40..0x7f).contains(&bytes[i - 1]));
            let string_end = bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\');
            if after_final || (bytes[i] == 0x1b && !string_end) {
                steps.push(Step::Feed(bytes[start..i].to_vec()));
                start = i;
            }
        }
        steps.push(Step::Feed(bytes[start..].to_vec()));
    }
    Case {
        steps,
        ..case.clone()
    }
}
