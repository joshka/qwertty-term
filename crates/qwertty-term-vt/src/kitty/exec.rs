//! Kitty graphics commands against the live terminal (graphics_exec.zig, vt-1.1.0).
//! Uploads belong to the active screen. Continuations contribute bytes and
//! may change quiet mode, but retain the opening command's identifiers,
//! frame parameters and deferred display.

use super::animation;
use super::command::{self, Command, Control, Response};
use super::image::{self, ImageDecoder, LoadingImage};
use super::storage::{Location, Placement, PlacementKey, Relative};
use crate::terminal::Terminal;

pub fn execute(terminal: &mut Terminal, cmd: &Command) -> Option<Response> {
    let images = &terminal.screen().kitty_images;
    let decoder = image::Decoder(images.png_decoder);
    let dir = images.image_limits.temporary_directory.clone();
    let dir = dir.unwrap_or_else(|| std::env::temp_dir().into());
    let log = images.log.clone();
    execute_with(terminal, cmd, &decoder, |medium, t, payload| {
        image::read_medium_with_log(&log, &dir, medium, t, payload)
    })
}

/// Execute with an embedding application's decoder and medium reader.
pub fn execute_with(
    terminal: &mut Terminal,
    cmd: &Command,
    decoder: &dyn ImageDecoder,
    read_medium: impl Fn(command::Medium, command::Transmission, &[u8]) -> Result<Vec<u8>, image::Error>
    + Copy,
) -> Option<Response> {
    let storage = &terminal.screen().kitty_images;
    if !storage.enabled() {
        return None;
    }
    let mut quiet = cmd.quiet;
    let ids = cmd.control.identifiers();
    let mut response = Response {
        id: ids.image_id,
        image_number: ids.image_number,
        placement_id: ids.placement_id,
        ..Default::default()
    };
    // Reject before any action can interrupt an upload or mutate storage.
    if ids.image_id != 0 && ids.image_number != 0 {
        response.message = "EINVAL: image ID and number are mutually exclusive".into();
        log_error(terminal, &response);
        return (quiet != command::Quiet::Failures).then_some(response);
    }
    let resp = match &cmd.control {
        Control::Query(t) => {
            if t.image_id == 0 {
                // There is no way to respond without an ID.
                response.message = "EINVAL: image ID required".into();
                log_error(terminal, &response);
                return None;
            }
            let log = storage.log.clone();
            if let Err(err) =
                LoadingImage::init_with_log(&log, cmd, &storage.image_limits, decoder, read_medium)
                    .and_then(|mut l| l.complete_with_log(decoder, &log))
            {
                encode_error(&mut response, err);
            }
            response
        }
        Control::Display(_) => display(terminal, cmd),
        Control::Delete(d) => {
            abandon_load(terminal);
            delete(terminal, d.action);
            return None;
        }
        Control::Transmit(_)
        | Control::TransmitAndDisplay { .. }
        | Control::TransmitAnimationFrame(_) => {
            let t = cmd.transmission().unwrap();
            if t.medium != command::Medium::Direct {
                abandon_load(terminal);
            }
            if let Some(load) = &mut terminal.screen_mut().kitty_loading {
                if quiet == command::Quiet::No {
                    quiet = load.quiet
                } else {
                    load.quiet = quiet
                }
            }
            transmit(terminal, cmd, decoder, read_medium)
        }
        Control::ControlAnimation(a) => {
            animation::control(&mut terminal.screen_mut().kitty_images, a)
        }
        Control::ComposeAnimation(c) => {
            animation::compose(&mut terminal.screen_mut().kitty_images, c)
        }
    };
    if !resp.ok() {
        log_error(terminal, &resp);
    }
    match quiet {
        command::Quiet::No if !resp.is_empty() => Some(resp),
        command::Quiet::Ok if !resp.ok() => Some(resp),
        _ => None,
    }
}

#[cold]
fn log_error(terminal: &Terminal, response: &Response) {
    terminal.log().warn(
        super::LOG_SCOPE,
        format_args!("erroneous kitty graphics response: {}", response.message),
    );
}

fn delete(terminal: &mut Terminal, action: command::Delete) {
    let geo = geometry(terminal);
    let s = terminal.screen_mut();
    s.kitty_images
        .delete(&mut s.pages, &geo, (s.cursor.x, s.cursor.y), action);
}

fn delete_replaced(terminal: &mut Terminal, id: u32) {
    if id != 0 {
        delete(
            terminal,
            command::Delete::Id {
                image_id: id,
                placement_id: 0,
                delete: true,
            },
        );
    }
}

fn abandon_load(terminal: &mut Terminal) {
    if let Some(load) = terminal.screen_mut().kitty_loading.take()
        && load.frame.is_none()
    {
        delete_replaced(terminal, load.response.id);
    }
}

fn transmit(
    terminal: &mut Terminal,
    cmd: &Command,
    decoder: &dyn ImageDecoder,
    read_medium: impl Fn(command::Medium, command::Transmission, &[u8]) -> Result<Vec<u8>, image::Error>,
) -> Response {
    let t = cmd.transmission().unwrap();
    let screen = terminal.screen_mut();
    let storage = &mut screen.kitty_images;
    let mut load = if let Some(mut load) = screen.kitty_loading.take() {
        if load.data.len().saturating_add(cmd.data.len()) > storage.total_limit {
            let mut response = std::mem::take(&mut load.response);
            if load.frame.is_none() {
                delete_replaced(terminal, response.id);
            }
            encode_error(&mut response, image::Error::OutOfMemory);
            return response;
        }
        if let Err(err) = load.add_data_with_log(&cmd.data, &storage.log) {
            let mut response = load.response.clone();
            let frame = load.frame.is_some();
            screen.kitty_loading = Some(load);
            if !frame {
                delete_replaced(terminal, response.id);
            }
            encode_error(&mut response, err);
            return response;
        }
        load
    } else if matches!(cmd.control, Control::TransmitAnimationFrame(_)) {
        match animation::start_frame(storage, cmd, decoder, read_medium) {
            Ok(load) => load,
            Err(response) => return response,
        }
    } else {
        let log = storage.log.clone();
        let limits = &storage.image_limits;
        let mut load = match LoadingImage::init_with_log(&log, cmd, limits, decoder, read_medium) {
            Ok(load) => load,
            Err(err) => {
                delete_replaced(terminal, t.image_id);
                let mut response = Response {
                    id: t.image_id,
                    image_number: t.image_number,
                    placement_id: t.placement_id,
                    ..Default::default()
                };
                encode_error(&mut response, err);
                return response;
            }
        };
        if load.image.id == 0 {
            load.image.implicit_id = load.image.number == 0;
            load.image.id = storage.next_image_id(load.image.implicit_id);
        }
        load
    };

    if t.more_chunks {
        if load.data.len() > storage.total_limit {
            delete_replaced(terminal, load.response.id);
            encode_error(&mut load.response, image::Error::OutOfMemory);
            return load.response;
        }
        screen.kitty_loading = Some(load);
        return Response::default();
    }
    if load.frame.is_some() {
        return animation::complete_frame(storage, &mut screen.pages, &mut load, decoder);
    }

    let result = load.complete_with_log(decoder, &storage.log);
    // Keep the original visible during a retransmission. Completion, even
    // a failed one, retires the old image and any dependent placements.
    let mut response = load.response;
    delete_replaced(terminal, response.id);
    let screen = terminal.screen_mut();
    let image = match result {
        Ok(image) => image,
        Err(err) => {
            encode_error(&mut response, err);
            return response;
        }
    };
    let id = image.id;
    let implicit = image.implicit_id;
    if screen
        .kitty_images
        .add_image(&mut screen.pages, image)
        .is_err()
    {
        encode_error(&mut response, image::Error::OutOfMemory);
        return response;
    }
    if let Some(mut d) = load.display {
        d.image_id = id;
        response = display(
            terminal,
            &Command {
                control: Control::Display(d),
                quiet: cmd.quiet,
                data: Vec::new(),
            },
        );
    }
    if implicit {
        return Response::default();
    }
    response.id = id;
    response
}

fn display(terminal: &mut Terminal, cmd: &Command) -> Response {
    let d = cmd.display().unwrap();
    let mut result = Response {
        id: d.image_id,
        image_number: d.image_number,
        placement_id: d.placement_id,
        ..Default::default()
    };
    if result.is_empty() {
        result.message = "EINVAL: image ID or number required".into();
        return result;
    }
    if d.virtual_placement && d.parent_id > 0 {
        result.message = "EINVAL: virtual placement cannot refer to a parent".into();
        return result;
    }
    let geo = geometry(terminal);
    let screen = terminal.screen_mut();
    let storage = &mut screen.kitty_images;
    let img = if d.image_id != 0 {
        storage.image_by_id(d.image_id)
    } else {
        storage.image_by_number(d.image_number)
    };
    let Some(img) = img else {
        result.message = "ENOENT: image not found".into();
        return result;
    };
    result.id = img.id;
    let location = if d.virtual_placement {
        Location::Virtual
    } else if d.parent_id != 0 {
        let child =
            (d.placement_id != 0).then(|| PlacementKey::external(result.id, d.placement_id));
        match storage.resolve_parent(&mut screen.pages, child, d.parent_id, d.parent_placement_id) {
            Ok(parent) => Location::Relative(Relative {
                parent,
                horizontal_offset: d.horizontal_offset,
                vertical_offset: d.vertical_offset,
            }),
            Err(message) => {
                result.message = message.into();
                return result;
            }
        }
    } else {
        // SAFETY: the cursor owns a tracked pin in this screen's list.
        let mut pin = unsafe { *screen.cursor.page_pin };
        pin.garbage = false;
        Location::Pin(screen.pages.track_pin(pin))
    };
    let mut p = Placement::new(location);
    p.x_offset = d.x_offset;
    p.y_offset = d.y_offset;
    p.source_x = d.x;
    p.source_y = d.y;
    p.source_width = d.width;
    p.source_height = d.height;
    p.columns = d.columns;
    p.rows = d.rows;
    p.z = d.z;
    let (x, y) = p.cell_offset(&geo);
    if geo.width_px >= u32::from(geo.cols) {
        p.x_offset = x
    }
    if geo.height_px >= u32::from(geo.rows) {
        p.y_offset = y
    }
    if storage
        .add_placement(&mut screen.pages, result.id, result.placement_id, p)
        .is_err()
    {
        p.deinit(&mut screen.pages);
        encode_error(&mut result, image::Error::OutOfMemory);
        return result;
    }
    if matches!(location, Location::Pin(_)) && d.cursor_movement.0 == command::CursorMovement::After
    {
        let (cols, rows) = p.grid_size(&storage.images[&result.id], &geo);
        let cursor = &screen.cursor;
        let target = u32::from(cursor.x).saturating_add(cols);
        let wraps = target >= u32::from(geo.cols);
        let requested = rows.saturating_sub(1).saturating_add(u32::from(wraps));
        let (x, y) = (cursor.x, cursor.y);
        let region = terminal.scrolling_region;
        let before_scroll = if (region.top..=region.bottom).contains(&y)
            && (region.left..=region.right).contains(&x)
        {
            region.bottom - y
        } else {
            0
        };
        // Bound work independently of client-supplied dimensions.
        for _ in 0..requested.min(u32::from(before_scroll) + u32::from(geo.rows)) {
            terminal.index();
        }
        let screen = terminal.screen_mut();
        screen.cursor.pending_wrap = false;
        screen.cursor_horizontal_absolute(if wraps { 0 } else { target as _ });
    }
    result
}

#[cfg(test)]
mod parity;

/// Snapshot the terminal geometry the placement model reads. Port of the ad-hoc
/// `t.cols`/`t.rows`/`t.width_px`/`t.height_px` reads in the Zig exec/storage.
fn geometry(terminal: &Terminal) -> super::TerminalGeometry {
    super::TerminalGeometry::new(
        terminal.cols,
        terminal.rows,
        terminal.width_px,
        terminal.height_px,
    )
}

/// Encode an error code into a response message. Port of `graphics_exec.encodeError`.
pub(super) fn encode_error(r: &mut Response, err: image::Error) {
    r.message = match err {
        image::Error::OutOfMemory => "ENOMEM: out of memory",
        image::Error::InsufficientData => "ENODATA: insufficient data",
        image::Error::InvalidData => "EINVAL: invalid data",
        image::Error::DecompressionFailed => "EINVAL: decompression failed",
        image::Error::FilePathTooLong => "EINVAL: file path too long",
        image::Error::TemporaryFileNotInTempDir => "EINVAL: temporary file not in temp dir",
        image::Error::TemporaryFileNotNamedCorrectly => {
            "EINVAL: temporary file not named correctly"
        }
        image::Error::UnsupportedFormat => "EINVAL: unsupported format",
        image::Error::UnsupportedMedium => "EINVAL: unsupported medium",
        image::Error::UnsupportedDepth => "EINVAL: unsupported pixel depth",
        image::Error::DimensionsRequired => "EINVAL: dimensions required",
        image::Error::DimensionsTooLarge => "EINVAL: dimensions too large",
    }
    .to_string();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::{Options, Terminal};

    fn term() -> Terminal {
        Terminal::new(Options {
            cols: 5,
            rows: 5,
            max_scrollback_bytes: Some(0),
            colors: crate::terminal::Colors::default(),
            ..Options::default()
        })
        .unwrap()
    }

    fn parse(s: &str) -> Command {
        command::Parser::parse_string(s.as_bytes()).expect("parse")
    }

    /// Port of `graphics_exec.zig:396-424`, "kittygfx more chunks with q=1".
    #[test]
    fn more_chunks_with_q1() {
        let mut t = term();

        // Initial chunk has q=1.
        let cmd = parse("a=T,f=24,t=d,i=1,s=1,v=2,c=10,r=1,m=1,q=1;////");
        assert!(execute(&mut t, &cmd).is_none());

        // Subsequent chunk has no q but should respect the initial q=1.
        let cmd = parse("m=0;////");
        assert!(execute(&mut t, &cmd).is_none());
    }

    /// Port of `graphics_exec.zig:426-454`, "kittygfx more chunks with q=0".
    #[test]
    fn more_chunks_with_q0() {
        let mut t = term();

        // Initial chunk has q=0.
        let cmd = parse("a=t,f=24,t=d,s=1,v=2,c=10,r=1,m=1,i=1,q=0;////");
        assert!(execute(&mut t, &cmd).is_none());

        // Subsequent chunk has no q so should respond OK.
        let cmd = parse("m=0;////");
        let resp = execute(&mut t, &cmd).expect("resp");
        assert!(resp.ok());
    }

    /// Port of `graphics_exec.zig:456-484`, "kittygfx more chunks with chunk
    /// increasing q".
    #[test]
    fn more_chunks_increasing_q() {
        let mut t = term();

        // Initial chunk has q=0.
        let cmd = parse("a=t,f=24,t=d,s=1,v=2,c=10,r=1,m=1,i=1,q=0;////");
        assert!(execute(&mut t, &cmd).is_none());

        // Subsequent chunk sets q=1 so should not respond.
        let cmd = parse("m=0,q=1;////");
        assert!(execute(&mut t, &cmd).is_none());
    }

    /// Port of `graphics_exec.zig:486-504`, "kittygfx default format is rgba".
    #[test]
    fn default_format_is_rgba() {
        let mut t = term();

        let cmd = parse("a=t,t=d,i=1,s=1,v=2,c=10,r=1;///////////");
        let resp = execute(&mut t, &cmd).expect("resp");
        assert!(resp.ok());

        let img = t.screen().kitty_images.image_by_id(1).expect("image");
        assert_eq!(img.format, command::Format::Rgba);
    }

    /// Port of `graphics_exec.zig:506-521`, "kittygfx test valid u32 (expect
    /// invalid image ID)".
    #[test]
    fn valid_u32_invalid_image_id() {
        let mut t = term();

        let cmd = parse("a=p,i=4294967295");
        let resp = execute(&mut t, &cmd).expect("resp");
        assert!(!resp.ok());
        assert_eq!(resp.message, "ENOENT: image not found");
    }

    /// Port of `graphics_exec.zig:523-538`, "kittygfx test valid i32 (expect
    /// invalid image ID)".
    #[test]
    fn valid_i32_invalid_image_id() {
        let mut t = term();

        let cmd = parse("a=p,i=1,z=-2147483648");
        let resp = execute(&mut t, &cmd).expect("resp");
        assert!(!resp.ok());
        assert_eq!(resp.message, "ENOENT: image not found");
    }

    /// Port of `graphics_exec.zig:540-556`, "kittygfx no response with no image
    /// ID or number".
    #[test]
    fn no_response_no_id_or_number() {
        let mut t = term();

        let cmd = parse("a=t,f=24,t=d,s=1,v=2,c=10,r=1,i=0,I=0;////////");
        assert!(execute(&mut t, &cmd).is_none());
    }

    /// Port of `graphics_exec.zig:558-574`, "kittygfx no response with no image
    /// ID or number load and display".
    #[test]
    fn no_response_no_id_or_number_load_and_display() {
        let mut t = term();

        let cmd = parse("a=T,f=24,t=d,s=1,v=2,c=10,r=1,i=0,I=0;////////");
        assert!(execute(&mut t, &cmd).is_none());
    }

    /// Regression for <https://github.com/joshka/qwertty-term/issues/327>: a
    /// chunked transmit-and-display (`a=T,m=1` with an INTERMEDIATE
    /// continuation chunk, not just an opening and a final one) must defer
    /// `display` on every chunk but the last, matching `LoadResult::more`'s
    /// own contract ("do not respond, do not display"). Before the fix,
    /// `load_and_add_image`'s continuation branch handed back the deferred
    /// display on every chunk, tripping `debug_assert!(!load.more)` in
    /// [`transmit`] as soon as a transfer needed more than two chunks.
    ///
    /// A 3x1 RGB image (9 bytes -> 12 base64 chars) split into three 4-char
    /// chunks, each a multiple of 4 as the protocol requires.
    #[test]
    fn chunked_transmit_and_display_defers_display_on_intermediate_chunk() {
        let mut t = term();

        // Opens the transfer; more chunks follow.
        let cmd = parse("a=T,f=24,s=3,v=1,t=d,i=1,m=1;AAEC");
        assert!(execute(&mut t, &cmd).is_none());

        // Intermediate continuation: this is the chunk that panicked pre-fix.
        let cmd = parse("m=1;AwQF");
        assert!(execute(&mut t, &cmd).is_none());

        // Final chunk: completes the transfer and performs the display.
        let cmd = parse("m=0;BgcI");
        execute(&mut t, &cmd);

        let storage = &t.screen().kitty_images;
        assert_eq!(storage.images.len(), 1);
        assert_eq!(storage.placements.len(), 1);
    }

    /// Port of `graphics_exec.zig:576-613`, "kittygfx retransmit same id gets
    /// fresh image generation".
    #[test]
    fn retransmit_same_id_fresh_generation() {
        let mut t = term();

        // Transmit a 1x2 RGB image with id=1.
        let cmd = parse("a=t,t=d,f=24,i=1,s=1,v=2;////////");
        let resp = execute(&mut t, &cmd).expect("resp");
        assert!(resp.ok());

        let gen1 = t.screen().kitty_images.image_by_id(1).unwrap().generation;
        assert!(gen1 > 0);
        assert_eq!(gen1, t.screen().kitty_images.generation);

        // Retransmit the same id with identical dimensions/length. Only the
        // generation reveals the contents were replaced.
        let cmd = parse("a=t,t=d,f=24,i=1,s=1,v=2;AAAAAAAA");
        let resp = execute(&mut t, &cmd).expect("resp");
        assert!(resp.ok());

        let gen2 = t.screen().kitty_images.image_by_id(1).unwrap().generation;
        assert!(gen2 > gen1);
        assert_eq!(gen2, t.screen().kitty_images.generation);
    }

    /// Port of `graphics_exec.zig:615-658`, "kittygfx delete then retransmit same
    /// id gets fresh generation".
    #[test]
    fn delete_then_retransmit_fresh_generation() {
        let mut t = term();

        // Transmit and display, then delete everything, then retransmit.
        let cmd = parse("a=T,t=d,f=24,i=1,s=1,v=2,c=1,r=1;////////");
        let resp = execute(&mut t, &cmd).expect("resp");
        assert!(resp.ok());

        let gen1 = t.screen().kitty_images.image_by_id(1).unwrap().generation;

        let cmd = parse("a=d,d=A");
        assert!(execute(&mut t, &cmd).is_none());
        assert!(t.screen().kitty_images.image_by_id(1).is_none());
        let gen_delete = t.screen().kitty_images.generation;
        assert!(gen_delete > gen1);

        let cmd = parse("a=t,t=d,f=24,i=1,s=1,v=2;////////");
        let resp = execute(&mut t, &cmd).expect("resp");
        assert!(resp.ok());

        let gen2 = t.screen().kitty_images.image_by_id(1).unwrap().generation;
        assert!(gen2 > gen1);
        assert!(gen2 > gen_delete);
    }
}
