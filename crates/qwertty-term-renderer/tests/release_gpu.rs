//! Hidden panes give back the GPU memory of their frames, and look the same when
//! they are drawn again.

#![cfg(target_os = "macos")]

use objc2_metal::MTLDevice;
use qwertty_term_font::coretext::Face;
use qwertty_term_font::{CodepointResolver, Collection, Grid, Metrics};
use qwertty_term_renderer::engine::{Engine, FrameOptions};
use qwertty_term_renderer::metal::Metal;
use qwertty_term_renderer::snapshot::FullSnapshot;
use qwertty_term_vt::stream::{Stream, TerminalHandler};
use qwertty_term_vt::terminal::{Options, Terminal};

const PANES: usize = 20;

fn draw(engine: &mut Engine, grid: &mut Grid, terminal: &Terminal) -> Vec<u8> {
    // The app's run loop does this for every tick.
    objc2::rc::autoreleasepool(|_| {
        let snapshot = FullSnapshot::capture(terminal, 0);
        engine.update_frame(&snapshot, grid, FrameOptions::default());
        engine.sync_atlas(grid).expect("sync atlas");
        engine.draw_frame().expect("draw frame")
    })
}

#[test]
fn released_panes_free_their_memory_and_draw_the_same_again() {
    let Ok(metal) = Metal::new() else {
        eprintln!("SKIP: no Metal device");
        return;
    };
    let face = Face::load_embedded(26.0).expect("embedded font");
    let metrics = Metrics::calc(face.face_metrics());
    let faces = Collection::new_with_default_fallbacks(face, 26.0).expect("fallbacks");
    let mut grid = Grid::new(CodepointResolver::new(faces), metrics).expect("grid");
    let mut stream = Stream::new(TerminalHandler::new(
        Terminal::new(Options {
            cols: 120,
            rows: 40,
            ..Default::default()
        })
        .unwrap(),
    ));
    for i in 0..40 {
        stream.feed(format!("\x1b[3{}mline {i} 👍🏽 界\x1b[m\r\n", i % 8).as_bytes());
    }
    let terminal = &stream.handler.terminal;

    let mib = || metal.device().currentAllocatedSize() as f64 / f64::from(1 << 20);
    let empty = mib();
    let mut panes: Vec<Engine> = (0..PANES)
        .map(|_| Engine::for_grid(&grid).expect("engine"))
        .collect();
    let mut before = Vec::new();
    // Each pane has three frames, which are all in use after three draws.
    for _ in 0..3 {
        for pane in &mut panes {
            before = draw(pane, &mut grid, terminal);
        }
    }
    let drawn = mib() - empty;
    objc2::rc::autoreleasepool(|_| {
        for pane in &mut panes {
            pane.release_gpu_resources().expect("release");
        }
    });
    let released = mib() - empty;
    eprintln!("{PANES} panes: {drawn:.1} MiB drawn, {released:.1} MiB released");
    assert!(
        released < drawn / 10.0,
        "{drawn:.1} MiB -> {released:.1} MiB"
    );

    let start = std::time::Instant::now();
    for pane in &mut panes {
        assert!(draw(pane, &mut grid, terminal) == before);
    }
    eprintln!("drawn again in {:?} each", start.elapsed() / PANES as u32);
}
