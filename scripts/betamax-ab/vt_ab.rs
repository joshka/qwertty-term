//! Records what a tape asks of the terminal engine, and replays it exactly.
//!
//! Two Betamax builds with different terminal engines replay the same log. Any difference in the
//! output comes from the engine, not from timing or from a program that behaves differently on
//! each run. Kept in qwertty-term under `scripts/betamax-ab/`; see the README there.
//!
//! ```text
//! vt_ab record <tape> <log>
//! vt_ab bytes <file> <log> [columns] [rows]
//! vt_ab replay <log> <results>
//! vt_ab show <log> <step> <directory>
//! ```

use std::cell::RefCell;
use std::error::Error;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::rc::Rc;

use base64::prelude::{Engine as _, BASE64_STANDARD};
use betamax_core::ghostty::{
    CaptureRequest, GhosttyFrameCapture, GhosttySession, PixelSize, TerminalCell, TerminalGrid,
    TerminalState, TerminalTheme, TextSettings,
};
use betamax_core::media::Frame;
use betamax_core::runner::TitleChange;
use betamax_core::tape::{KeyModifiers, MouseButton, MouseEvent, ScrollDirection};
use betamax_core::{FrameCapture, Runner, Tape, TerminalSession};
use serde_json::{json, Value};

type Fallible<T = ()> = Result<T, Box<dyn Error>>;
type Log = Rc<RefCell<BufWriter<File>>>;

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {}", error.to_string().replace('\n', " "));
        std::process::exit(1);
    }
}

fn run() -> Fallible {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["record", tape, log] => record(Path::new(tape), Path::new(log)),
        ["bytes", file, log] => bytes(Path::new(file), Path::new(log), 100, 30),
        ["bytes", file, log, columns, rows] => bytes(
            Path::new(file),
            Path::new(log),
            columns.parse()?,
            rows.parse()?,
        ),
        ["replay", log, results] => replay(Path::new(log), Path::new(results)),
        ["show", log, step, directory] => show(Path::new(log), step.parse()?, Path::new(directory)),
        _ => Err("usage: vt_ab record|bytes|replay|show ... (see the source)".into()),
    }
}

/// Runs a tape as Betamax does, logging each call to the terminal session.
fn record(tape_path: &Path, log: &Path) -> Fallible {
    let tape = Tape::parse_file(tape_path, &mut |_| {})?;
    let log = Rc::new(RefCell::new(BufWriter::new(File::create(log)?)));
    let capture = Recorder { log: log.clone() };
    Runner::with_capture(capture)
        .with_tape_dir(tape_path.parent().unwrap_or(Path::new(".")))
        .run_artifacts(&tape)?;
    log.borrow_mut().flush()?;
    Ok(())
}

/// Makes a log from raw terminal output, with a frame about every 2 KiB.
fn bytes(file: &Path, log: &Path, columns: u16, rows: u16) -> Fallible {
    let text = TextSettings::default();
    let canvas = PixelSize::new(
        u32::from(columns) * text.cell_width() + 2 * text.padding,
        u32::from(rows) * text.cell_height() + 2 * text.padding,
    );
    let mut log = BufWriter::new(File::create(log)?);
    let request = CaptureRequest {
        canvas,
        grid: TerminalGrid::new(columns, rows),
        text,
        theme: TerminalTheme::default(),
    };
    writeln!(log, "{}", request_to_json(&request))?;
    let bytes = fs::read(file)?;
    for chunk in bytes.chunks(2048.max(bytes.len() / 200)) {
        writeln!(log, "{}", json!(["write", BASE64_STANDARD.encode(chunk)]))?;
        writeln!(log, "{}", json!(["capture", true]))?;
        writeln!(log, "{}", json!(["reply"]))?;
    }
    log.flush()?;
    Ok(())
}

/// Replays a log and writes one line of results for each step that returns something.
fn replay(log: &Path, results: &Path) -> Fallible {
    let mut results = BufWriter::new(File::create(results)?);
    let mut session = None;
    for (step, line) in BufReader::new(File::open(log)?).lines().enumerate() {
        let call: Value = serde_json::from_str(&line?)?;
        if let Some(outcome) = apply(&mut session, &call)? {
            writeln!(results, "{step}\t{}\t{outcome}", name(&call))?;
        }
    }
    results.flush()?;
    Ok(())
}

/// Replays a log up to one step, then writes the frame, state and text there.
fn show(log: &Path, last: usize, directory: &Path) -> Fallible {
    let mut session = None;
    for line in BufReader::new(File::open(log)?).lines().take(last) {
        apply(&mut session, &serde_json::from_str(&line?)?)?;
    }
    let line = BufReader::new(File::open(log)?).lines().nth(last);
    let call: Value = serde_json::from_str(&line.ok_or("the log has no such step")??)?;
    fs::create_dir_all(directory)?;
    // Repeat the frame's own cursor choice. Other steps are applied before looking.
    let cursor = if name(&call) == "capture" {
        call[1].as_bool().unwrap_or(true)
    } else {
        apply(&mut session, &call)?;
        true
    };
    let session = session.as_mut().ok_or("no session is open at that step")?;
    let frame = session.capture_frame_with_cursor(cursor)?;
    let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba()?)
        .ok_or("the frame has the wrong size")?;
    image.save(directory.join("frame.png"))?;
    let state = serde_json::to_string_pretty(&session.terminal_state()?)?;
    fs::write(directory.join("state.json"), state)?;
    fs::write(
        directory.join("cells.json"),
        cell_lines(&session.viewport_cells()?)?,
    )?;
    fs::write(directory.join("text.txt"), session.screen_text()?)?;
    Ok(())
}

fn cell_lines(rows: &[Vec<TerminalCell>]) -> Fallible<String> {
    let mut out = String::new();
    for (y, row) in rows.iter().enumerate() {
        for (x, cell) in row.iter().enumerate() {
            out += &format!("{y},{x} {}\n", serde_json::to_string(cell)?);
        }
    }
    Ok(out)
}

fn name(call: &Value) -> &str {
    call[0].as_str().unwrap_or("?")
}

fn hash(value: &(impl Hash + ?Sized)) -> String {
    let mut hasher = std::hash::DefaultHasher::new();
    value.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn frame_hash(frame: &Frame) -> Fallible<String> {
    Ok(hash(&(frame.width, frame.height, frame.rgba()?)))
}

/// Errors are results too: both engines should refuse the same input.
fn outcome<T>(
    result: betamax_core::Result<T>,
    print: impl FnOnce(T) -> Fallible<String>,
) -> Fallible<Option<String>> {
    match result {
        Ok(value) => print(value).map(Some),
        Err(error) => Ok(Some(format!(
            "error: {}",
            error.to_string().replace('\n', " ")
        ))),
    }
}

/// Applies one logged call, returning what a difference would show up in.
fn apply(open: &mut Option<GhosttySession>, call: &Value) -> Fallible<Option<String>> {
    if name(call) == "open" {
        *open = Some(GhosttyFrameCapture.open(request_from_json(call)?)?);
        return Ok(None);
    }
    let session = open
        .as_mut()
        .ok_or("the log does not open a session first")?;
    let small = |value: &Value| u16::try_from(value.as_u64().unwrap_or(0)).unwrap_or(u16::MAX);
    match name(call) {
        "write" => {
            session.write_vt(&BASE64_STANDARD.decode(call[1].as_str().unwrap_or_default())?);
            Ok(Some(format!(
                "sync={} held={}",
                session.synchronized_update_active(),
                session.held_frame_ready()
            )))
        }
        "capture" => {
            let frame = session.capture_frame_with_cursor(call[1].as_bool().unwrap_or(true));
            let frame = outcome(frame, |frame| frame_hash(&frame))?.unwrap_or_default();
            let frame = frame.replace(' ', "_");
            // Look at the rest of the state here too, whether or not the tape did.
            let mut results = format!("frame={frame}");
            for look in ["state", "cells", "text"] {
                let looked = apply(open, &json!([look]))?.unwrap_or_default();
                results += &format!(" {look}={}", looked.replace(' ', "_"));
            }
            let animating = open.as_ref().is_some_and(TerminalSession::animating);
            Ok(Some(format!("{results} animating={animating}")))
        }
        "enable-titles" => outcome(session.enable_title_capture(), |()| Ok("ok".into())),
        "title-cursor" => {
            session.set_title_capture_cursor(call[1].as_bool());
            Ok(None)
        }
        "titles" => outcome(session.take_title_changes(), |changes| {
            let mut out = String::new();
            for change in changes {
                let frame = change.frame.as_ref().map(frame_hash).transpose()?;
                out += &format!("{:?} frame={} ", change.title, frame.unwrap_or_default());
            }
            Ok(out)
        }),
        "text" => outcome(session.screen_text(), |text| Ok(hash(&text))),
        "lines" => outcome(session.viewport_lines(), |lines| Ok(hash(&lines))),
        "state" => outcome(session.terminal_state(), |state| {
            Ok(hash(&serde_json::to_string(&state)?))
        }),
        "cells" => outcome(session.viewport_cells(), |cells| {
            Ok(hash(&serde_json::to_string(&cells)?))
        }),
        "resize" => {
            let grid = TerminalGrid::new(small(&call[1]), small(&call[2]));
            outcome(session.resize(grid), |()| Ok("ok".into()))
        }
        "mouse" => {
            let (event, modifiers) = mouse_from_json(call)?;
            outcome(session.mouse_input(event, modifiers), |bytes| {
                Ok(bytes.escape_ascii().to_string())
            })
        }
        "scroll" => {
            let rows = isize::try_from(call[1].as_i64().unwrap_or(0))?;
            outcome(session.scroll_viewport(rows), |()| Ok("ok".into()))
        }
        "scroll-bottom" => {
            session.scroll_viewport_to_bottom();
            Ok(None)
        }
        "reply" => Ok(Some(
            session.take_pending_pty_reply().escape_ascii().to_string(),
        )),
        "sync" => Ok(Some(session.synchronized_update_active().to_string())),
        "held" => Ok(Some(session.held_frame_ready().to_string())),
        "animating" => Ok(Some(session.animating().to_string())),
        "has-titles" => Ok(Some(session.supports_title_capture().to_string())),
        "end-sync" => {
            session.end_synchronized_update();
            Ok(None)
        }
        other => Err(format!("unknown step {other}").into()),
    }
}

fn request_to_json(request: &CaptureRequest) -> Value {
    let theme = &request.theme;
    let mut colors = Vec::new();
    for color in [&theme.background, &theme.foreground, &theme.cursor]
        .into_iter()
        .chain(&theme.palette)
    {
        colors.push(json!([color.r, color.g, color.b]));
    }
    json!([
        "open",
        {
            "canvas": [request.canvas.width, request.canvas.height],
            "grid": [request.grid.columns, request.grid.rows],
            "font_size": request.text.font_size,
            "font_family": request.text.font_family,
            "letter_spacing": request.text.letter_spacing,
            "line_height": request.text.line_height,
            "padding": request.text.padding,
            "theme": theme.name,
            "colors": colors,
        }
    ])
}

fn request_from_json(call: &Value) -> Fallible<CaptureRequest> {
    let request = &call[1];
    let int = |value: &Value| u32::try_from(value.as_u64().unwrap_or(0));
    let float = |value: &Value| value.as_f64().unwrap_or(0.0) as f32;
    let mut theme = TerminalTheme {
        name: request["theme"].as_str().unwrap_or_default().to_string(),
        ..TerminalTheme::default()
    };
    let slots = [
        &mut theme.background,
        &mut theme.foreground,
        &mut theme.cursor,
    ]
    .into_iter()
    .chain(&mut theme.palette);
    for (index, slot) in slots.enumerate() {
        let color = &request["colors"][index];
        slot.r = u8::try_from(int(&color[0])?)?;
        slot.g = u8::try_from(int(&color[1])?)?;
        slot.b = u8::try_from(int(&color[2])?)?;
    }
    Ok(CaptureRequest {
        canvas: PixelSize::new(int(&request["canvas"][0])?, int(&request["canvas"][1])?),
        grid: TerminalGrid::new(
            u16::try_from(int(&request["grid"][0])?)?,
            u16::try_from(int(&request["grid"][1])?)?,
        ),
        text: TextSettings {
            font_size: float(&request["font_size"]),
            font_family: request["font_family"].as_str().map(str::to_string),
            letter_spacing: float(&request["letter_spacing"]),
            line_height: float(&request["line_height"]),
            padding: int(&request["padding"])?,
        },
        theme,
    })
}

const BUTTONS: [(&str, MouseButton); 3] = [
    ("left", MouseButton::Left),
    ("middle", MouseButton::Middle),
    ("right", MouseButton::Right),
];
const WHEEL: [(&str, ScrollDirection); 4] = [
    ("up", ScrollDirection::Up),
    ("down", ScrollDirection::Down),
    ("left", ScrollDirection::Left),
    ("right", ScrollDirection::Right),
];

fn mouse_to_json(event: MouseEvent, modifiers: KeyModifiers) -> Value {
    let button = |wanted| {
        BUTTONS
            .iter()
            .find(|(_, button)| *button == wanted)
            .map(|b| b.0)
    };
    let wheel = |wanted| WHEEL.iter().find(|(_, way)| *way == wanted).map(|w| w.0);
    let event = match event {
        MouseEvent::Move { column, row } => json!(["move", column, row]),
        MouseEvent::Down(which) => json!(["down", button(which)]),
        MouseEvent::Up(which) => json!(["up", button(which)]),
        MouseEvent::Scroll { direction, count } => json!(["scroll", wheel(direction), count]),
    };
    json!([
        "mouse",
        event,
        [modifiers.alt, modifiers.ctrl, modifiers.shift]
    ])
}

fn mouse_from_json(call: &Value) -> Fallible<(MouseEvent, KeyModifiers)> {
    let event = &call[1];
    let number = |value: &Value| u16::try_from(value.as_u64().unwrap_or(0));
    let button = || {
        let found = BUTTONS.iter().find(|(name, _)| event[1] == *name);
        found.map(|b| b.1).ok_or("unknown button")
    };
    let parsed = match name(event) {
        "move" => MouseEvent::Move {
            column: number(&event[1])?,
            row: number(&event[2])?,
        },
        "down" => MouseEvent::Down(button()?),
        "up" => MouseEvent::Up(button()?),
        "scroll" => MouseEvent::Scroll {
            direction: WHEEL
                .iter()
                .find(|(name, _)| event[1] == *name)
                .ok_or("unknown wheel direction")?
                .1,
            count: number(&event[2])?,
        },
        other => return Err(format!("unknown mouse event {other}").into()),
    };
    let held = |index: usize| call[2][index].as_bool().unwrap_or(false);
    Ok((
        parsed,
        KeyModifiers {
            alt: held(0),
            ctrl: held(1),
            shift: held(2),
        },
    ))
}

struct Recorder {
    log: Log,
}

impl FrameCapture for Recorder {
    type Session = Recording;

    fn open(&mut self, request: CaptureRequest) -> betamax_core::Result<Recording> {
        let open = request_to_json(&request);
        let recording = Recording {
            session: GhosttyFrameCapture.open(request)?,
            log: self.log.clone(),
            asked: RefCell::default(),
        };
        recording.note(&open);
        Ok(recording)
    }
}

/// A real session that logs each call which can change it or read from it.
struct Recording {
    session: GhosttySession,
    log: Log,
    asked: RefCell<Vec<&'static str>>,
}

impl Recording {
    /// Log a question that decides when Betamax captures a frame. It asks these while it waits, so
    /// asking the same ones again before anything else happens is logged once.
    fn note_query(&self, query: &'static str) {
        if !self.asked.borrow().contains(&query) {
            self.write(&json!([query]));
            self.asked.borrow_mut().push(query);
        }
    }

    fn note(&self, call: &Value) {
        self.asked.borrow_mut().clear();
        self.write(call);
    }

    fn write(&self, call: &Value) {
        writeln!(self.log.borrow_mut(), "{call}").expect("the log is writable");
    }
}

impl TerminalSession for Recording {
    fn write_vt(&mut self, bytes: &[u8]) {
        self.note(&json!(["write", BASE64_STANDARD.encode(bytes)]));
        self.session.write_vt(bytes);
    }

    fn capture_frame_with_cursor(&mut self, cursor_visible: bool) -> betamax_core::Result<Frame> {
        self.note(&json!(["capture", cursor_visible]));
        self.session.capture_frame_with_cursor(cursor_visible)
    }

    fn supports_title_capture(&self) -> bool {
        self.note_query("has-titles");
        self.session.supports_title_capture()
    }

    fn enable_title_capture(&mut self) -> betamax_core::Result<()> {
        self.note(&json!(["enable-titles"]));
        self.session.enable_title_capture()
    }

    fn set_title_capture_cursor(&mut self, cursor_visible: Option<bool>) {
        self.note(&json!(["title-cursor", cursor_visible]));
        self.session.set_title_capture_cursor(cursor_visible);
    }

    fn take_title_changes(&mut self) -> betamax_core::Result<Vec<TitleChange>> {
        self.note(&json!(["titles"]));
        self.session.take_title_changes()
    }

    fn screen_text(&mut self) -> betamax_core::Result<String> {
        self.note(&json!(["text"]));
        self.session.screen_text()
    }

    fn viewport_lines(&mut self) -> betamax_core::Result<Vec<String>> {
        self.note(&json!(["lines"]));
        self.session.viewport_lines()
    }

    fn terminal_state(&mut self) -> betamax_core::Result<TerminalState> {
        self.note(&json!(["state"]));
        self.session.terminal_state()
    }

    fn viewport_cells(&mut self) -> betamax_core::Result<Vec<Vec<TerminalCell>>> {
        self.note(&json!(["cells"]));
        self.session.viewport_cells()
    }

    fn resize(&mut self, grid: TerminalGrid) -> betamax_core::Result<()> {
        self.note(&json!(["resize", grid.columns, grid.rows]));
        self.session.resize(grid)
    }

    fn mouse_input(
        &mut self,
        event: MouseEvent,
        modifiers: KeyModifiers,
    ) -> betamax_core::Result<Vec<u8>> {
        self.note(&mouse_to_json(event, modifiers));
        self.session.mouse_input(event, modifiers)
    }

    fn scroll_viewport(&mut self, rows: isize) -> betamax_core::Result<()> {
        self.note(&json!(["scroll", rows]));
        self.session.scroll_viewport(rows)
    }

    fn scroll_viewport_to_bottom(&mut self) {
        self.note(&json!(["scroll-bottom"]));
        self.session.scroll_viewport_to_bottom();
    }

    fn take_pending_pty_reply(&mut self) -> Vec<u8> {
        self.note(&json!(["reply"]));
        self.session.take_pending_pty_reply()
    }

    fn synchronized_update_active(&self) -> bool {
        self.note_query("sync");
        self.session.synchronized_update_active()
    }

    fn animating(&self) -> bool {
        self.note_query("animating");
        self.session.animating()
    }

    fn held_frame_ready(&self) -> bool {
        self.note_query("held");
        self.session.held_frame_ready()
    }

    fn end_synchronized_update(&mut self) {
        self.note(&json!(["end-sync"]));
        self.session.end_synchronized_update();
    }
}
