//! Kitty a=f, a=a and a=c. Port of graphics_exec.zig:452-988 (vt-1.1.0).

use super::{DEFAULT_GAP_MS, Frame, State};
use crate::kitty::command::{
    AnimationAction, AnimationControl, AnimationFrameComposition, Command, Control, Format, Medium,
    Response, Transmission,
};
use crate::kitty::exec::encode_error;
use crate::kitty::image::{self, FrameContext, Image, ImageDecoder, LoadingImage};
use crate::kitty::{ImageStorage, pixel};
use crate::pagelist::PageList;

fn error(mut response: Response, message: &str) -> Response {
    response.message = message.into();
    response
}

fn resolve(storage: &ImageStorage, response: &Response) -> Result<u32, Response> {
    if response.id == 0 && response.image_number == 0 {
        return Err(error(
            response.clone(),
            "EINVAL: image ID or number required",
        ));
    }
    storage
        .animation_id(response.id, response.image_number)
        .ok_or_else(|| error(response.clone(), "ENOENT: image not found"))
}

/// Resolve the target once at the start. A continuation supplies only bytes,
/// so keep both the original command and the generation it was addressed to.
pub(crate) fn start_frame(
    storage: &ImageStorage,
    cmd: &Command,
    decoder: &dyn ImageDecoder,
    read_medium: impl FnOnce(Medium, Transmission, &[u8]) -> Result<Vec<u8>, image::Error>,
) -> Result<LoadingImage, Response> {
    let Control::TransmitAnimationFrame(f) = cmd.control else {
        unreachable!()
    };
    let t = f.transmission;
    let mut response = Response {
        id: t.image_id,
        image_number: t.image_number,
        placement_id: t.placement_id,
        frame: f.edit_frame,
        ..Default::default()
    };
    response.id = resolve(storage, &response)?;
    let (log, limits) = (storage.log.clone(), &storage.image_limits);
    let mut loading = match LoadingImage::init_with_log(&log, cmd, limits, decoder, read_medium) {
        Ok(loading) => loading,
        Err(e) => {
            encode_error(&mut response, e);
            return Err(response);
        }
    };
    if t.more_chunks && loading.data.len() > storage.total_limit {
        return Err(error(response, "ENOMEM: out of memory"));
    }
    loading.frame = Some(FrameContext {
        cmd: f,
        image_generation: storage.images[&response.id].generation,
    });
    loading.response.id = response.id;
    Ok(loading)
}

fn convert_image_to_rgba(storage: &mut ImageStorage, id: u32) {
    let img = storage.images.get_mut(&id).unwrap();
    if img.format != Format::Rgba {
        let rgba = pixel::rgba(img.format, &img.data).into_owned();
        storage.total_bytes = storage.total_bytes - img.data.len() + rgba.len();
        img.data = rgba;
        img.format = Format::Rgba;
        storage.mark_image_content_changed(id);
    }
}

pub(crate) fn complete_frame(
    storage: &mut ImageStorage,
    pages: &mut PageList,
    loading: &mut LoadingImage,
    decoder: &dyn ImageDecoder,
) -> Response {
    let mut response = std::mem::take(&mut loading.response);
    let context = loading.frame.expect("frame load");
    let f = context.cmd;
    let Some(id) = storage.animation_id(loading.image.id, loading.image.number) else {
        return error(response, "ENOENT: image not found");
    };
    let img = &storage.images[&id];
    if img.generation != context.image_generation {
        return error(response, "ENOENT: image not found");
    }
    if img.pending_len.is_some() {
        return error(response, "EINVAL: image data incomplete");
    }
    let frame = match loading.complete_with_log(decoder, &storage.log) {
        Ok(frame) => frame,
        Err(e) => {
            encode_error(&mut response, e);
            return response;
        }
    };
    if frame.width > img.width || frame.height > img.height {
        return error(response, "EINVAL: frame dimensions exceed image");
    }
    let src = pixel::rgba(frame.format, &frame.data);
    let dimensions = (img.width, img.height);
    let paint = |dst: &mut [u8]| {
        pixel::compose_rect(
            dst,
            dimensions,
            &src,
            (frame.width, frame.height),
            (f.x, f.y),
            f.composition_mode.0,
        );
    };
    convert_image_to_rgba(storage, id);
    let img = storage.images.get_mut(&id).unwrap();
    let count = img.animation.get_or_insert_default().frame_count();
    if (1..=count).contains(&f.edit_frame) {
        response.frame = f.edit_frame;
        if img.frame_data(f.edit_frame).is_none() {
            return error(response, "EINVAL: frame data incomplete");
        }
        let anim = img.animation.as_mut().unwrap();
        let index = f.edit_frame - 1;
        if f.gap_ms != 0 {
            anim.set_gap_at(index, f.gap_ms.max(0) as u32);
        }
        if index == 0 {
            paint(&mut img.data);
        } else {
            paint(&mut anim.frames[index as usize - 1].data);
        }
        if index == anim.current_index {
            anim.frame_shown_at_ms = None;
            storage.mark_image_content_changed(id);
        } else {
            storage.mark_mutated();
        }
        return response;
    }

    // The new frame is a complete canvas. Charge it before allocating, and
    // look up the image again because reserving may evict other images.
    response.frame = count + 1;
    if f.create_frame != 0 && img.frame_data(f.create_frame).is_none() {
        return error(response, "EINVAL: base frame not found");
    }
    let len = img.width as usize * img.height as usize * 4;
    if storage.reserve_animation_bytes(pages, id, len).is_err() {
        return error(response, "ENOSPC: animation frame storage full");
    }
    let img = storage.images.get_mut(&id).unwrap();
    let mut data = Vec::new();
    if data.try_reserve_exact(len).is_err()
        || img
            .animation
            .as_mut()
            .unwrap()
            .frames
            .try_reserve(1)
            .is_err()
    {
        storage.total_bytes -= len;
        return error(response, "ENOMEM: out of memory");
    }
    if f.create_frame != 0 {
        data.extend_from_slice(img.frame_data(f.create_frame).unwrap());
    } else {
        data.resize(len, 0);
        if f.background != Default::default() {
            pixel::fill_background(&mut data, f.background);
        }
    }
    paint(&mut data);
    let gap_ms = if f.gap_ms == 0 {
        DEFAULT_GAP_MS
    } else {
        f.gap_ms.max(0) as u32
    };
    img.animation.as_mut().unwrap().frames.push(Frame {
        data,
        gap_ms,
        pending_len: 0,
    });
    storage.mark_mutated();
    response
}

pub(crate) fn control(storage: &mut ImageStorage, a: &AnimationControl) -> Response {
    let response = Response {
        id: a.image_id,
        image_number: a.image_number,
        placement_id: a.placement_id,
        ..Default::default()
    };
    let id = match resolve(storage, &response) {
        Ok(id) => id,
        Err(e) => return e,
    };
    let anim = storage
        .images
        .get_mut(&id)
        .unwrap()
        .animation
        .get_or_insert_default();
    let frames = 1..=anim.frame_count();
    let change_gap = frames.contains(&a.frame) && a.gap_ms != 0;
    if change_gap {
        anim.set_gap_at(a.frame - 1, a.gap_ms.max(0) as u32);
    }
    let change_frame =
        frames.contains(&a.current_frame) && a.current_frame - 1 != anim.current_index;
    if change_frame {
        anim.current_index = a.current_frame - 1;
        anim.frame_shown_at_ms = None;
    }
    if a.action != AnimationAction::Invalid {
        let old = anim.state;
        anim.state = match a.action {
            AnimationAction::Invalid => unreachable!(),
            AnimationAction::Stop => State::Stopped,
            AnimationAction::RunWait => State::Loading,
            AnimationAction::Run => State::Running,
        };
        if old == State::Stopped && anim.state != State::Stopped {
            anim.frame_shown_at_ms = None;
        }
        anim.current_loop = 0;
    }
    if a.loops != 0 {
        anim.max_loops = a.loops - 1;
    }
    // Preserve the order of the per-key storage and displayed-image stamps.
    if change_gap {
        storage.mark_mutated();
    }
    if change_frame {
        storage.mark_image_content_changed(id);
    }
    if a.action != AnimationAction::Invalid {
        storage.mark_mutated();
    }
    if a.loops != 0 {
        storage.mark_mutated();
    }
    Response::default()
}

/// Borrow two validated canvases, using None for a self-copy.
fn canvases(img: &mut Image, src: u32, dst: u32) -> (&mut [u8], Option<&[u8]>) {
    if src == 1 && dst == 1 {
        return (&mut img.data, None);
    }
    let frames = &mut img.animation.as_mut().unwrap().frames;
    match (src, dst) {
        (1, d) => (&mut frames[d as usize - 2].data, Some(&img.data)),
        (s, 1) => (&mut img.data, Some(&frames[s as usize - 2].data)),
        (s, d) if s == d => (&mut frames[d as usize - 2].data, None),
        (s, d) => {
            let [src, dst] = frames
                .get_disjoint_mut([s as usize - 2, d as usize - 2])
                .unwrap();
            (&mut dst.data, Some(&src.data))
        }
    }
}

pub(crate) fn compose(storage: &mut ImageStorage, c: &AnimationFrameComposition) -> Response {
    let mut response = Response {
        id: c.image_id,
        image_number: c.image_number,
        placement_id: c.placement_id,
        ..Default::default()
    };
    let id = match resolve(storage, &response) {
        Ok(id) => id,
        Err(e) => return e,
    };
    response.id = id;
    let img = &storage.images[&id];
    if img.pending_len.is_some() {
        return error(response, "EINVAL: image data incomplete");
    }
    if img.frame_data(c.source_frame).is_none() {
        return error(response, "ENOENT: source frame not found");
    }
    if img.frame_data(c.dest_frame).is_none() {
        return error(response, "ENOENT: destination frame not found");
    }
    let width = if c.width == 0 { img.width } else { c.width };
    let height = if c.height == 0 { img.height } else { c.height };
    let fits = |x: u32, y: u32| {
        u64::from(x) + u64::from(width) <= u64::from(img.width)
            && u64::from(y) + u64::from(height) <= u64::from(img.height)
    };
    if !fits(c.x, c.y) {
        return error(response, "EINVAL: destination rectangle out of bounds");
    }
    if !fits(c.left_edge, c.top_edge) {
        return error(response, "EINVAL: source rectangle out of bounds");
    }
    if c.source_frame == c.dest_frame
        && c.x.abs_diff(c.left_edge) < width
        && c.y.abs_diff(c.top_edge) < height
    {
        return error(
            response,
            "EINVAL: source and destination rectangles overlap",
        );
    }

    convert_image_to_rgba(storage, id);
    let img = storage.images.get_mut(&id).unwrap();
    let stride = img.width;
    let (dst, src) = canvases(img, c.source_frame, c.dest_frame);
    pixel::compose_canvas_rect(
        dst,
        src,
        stride,
        (width, height),
        (c.left_edge, c.top_edge),
        (c.x, c.y),
        c.composition_mode.0,
    );
    if img.animation.as_ref().map_or(0, |a| a.current_index) == c.dest_frame - 1 {
        storage.mark_image_content_changed(id);
    } else {
        storage.mark_mutated();
    }
    response
}
