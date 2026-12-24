use super::*;
use crate::snapshot_format::{fixture, record};

macro_rules! golden {
    ($name:literal) => {
        fixture(include_str!(concat!(
            "../testdata/kitty-",
            $name,
            "-v1.hex"
        )))
    };
}

// Check exact record-level re-encoding against the pinned Zig fixtures.
// Keep the comparison independent of the caller's choice of payload order.
fn decode(bytes: &[u8]) -> [Graphics; 2] {
    let mut input = bytes;
    record::envelope(&mut input).unwrap();
    let mut screens = [Graphics::default(), Graphics::default()];
    let mut key = 0;
    let mut history = false;
    let mut payloads = Vec::new();
    loop {
        let (tag, mut data) = record::read(&mut input).unwrap();
        match tag {
            2 | 4 => {
                key = u16::read(&mut data).unwrap() as usize;
                history = tag == 4;
            }
            3 => {
                let cols = u16::read(&mut data).unwrap();
                let rows = u16::read(&mut data).unwrap();
                screens[key].page(rows, cols, history);
            }
            6 => break,
            8 => {
                screens[key].read(tag, data).unwrap();
                assert_eq!(screens[key].storage().unwrap().unwrap(), data);
            }
            9 => {
                let target = u16::read(&mut &data[..]).unwrap() as usize;
                screens[target].read(tag, data).unwrap();
                payloads.push(data.to_vec());
            }
            10 => {
                let g = &mut screens[key];
                g.read(tag, data).unwrap();
                assert_eq!(
                    g.placements(g.pending.history_count - 1).unwrap().unwrap(),
                    data
                );
            }
            _ => {}
        }
    }
    let mut encoded = Vec::new();
    for screen in &mut screens {
        screen.finish().unwrap();
        encoded.extend(screen.payloads());
    }
    payloads.sort();
    encoded.sort();
    assert_eq!(encoded, payloads);
    screens
}

#[test]
fn golden_placements() {
    let [g, _] = decode(&golden!("placed"));
    let s = g.state().unwrap();
    assert_eq!(
        s.images[0].pixels.data.as_ref().unwrap(),
        &[255, 0, 0, 255].repeat(64)
    );
    assert_eq!(s.placements[0].geometry.columns, 2);
    let [g, _] = decode(&golden!("source-rect"));
    let r = g.state().unwrap().placements[0].geometry;
    assert_eq!(
        (r.source_x, r.source_y, r.source_width, r.source_height),
        (1, 1, 2, 2)
    );
    assert_eq!((r.x_offset, r.y_offset, r.z), (3, 4, -5));
    let [g, _] = decode(&golden!("virtual"));
    assert_eq!(g.state().unwrap().placements[0].location, Location::Virtual);
    let [g, _] = decode(&golden!("relative"));
    let p = &g.state().unwrap().placements;
    assert_eq!(p.len(), 3);
    assert_eq!(
        p[2].location,
        Location::Relative {
            parent: p[1].key,
            horizontal: -1,
            vertical: 1
        }
    );
}

#[test]
fn golden_history() {
    let [g, _] = decode(&golden!("history"));
    let s = g.state().unwrap();
    assert_eq!(s.placements.len(), 1);
    assert_eq!(s.history[&0][0].key.id, 2);
    assert_eq!(s.history[&1][0].key.id, 1);
    assert_eq!(s.history[&1].len(), 2);
    let [g, _] = decode(&golden!("payload-in-history"));
    assert!(
        g.state()
            .unwrap()
            .images
            .iter()
            .all(|i| i.pixels.data.is_some())
    );
}

#[test]
fn golden_animation_and_loading() {
    let [g, _] = decode(&golden!("animation"));
    let a = g.state().unwrap().images[0].animation.as_ref().unwrap();
    assert_eq!((a.state, a.current_index, a.root_gap_ms), (2, 1, 30));
    assert_eq!((a.frames[0].gap_ms, a.frames[1].gap_ms), (50, 70));
    assert_eq!(
        a.frames[0].pixels.data.as_deref(),
        Some(&[0, 255, 0, 255, 0, 255, 0, 255][..])
    );
    let [g, _] = decode(&golden!("loading"));
    let load = g.state().unwrap().loading.as_ref().unwrap();
    assert_eq!(load.info.id, 6);
    assert_eq!(load.data, [7, 7, 7, 255, 7, 7]);
    assert_eq!(load.display.unwrap().columns, 1);
}

#[test]
fn golden_alternate() {
    let [a, b] = decode(&golden!("alternate"));
    assert_eq!(
        a.state().unwrap().images[0].pixels.data.as_deref(),
        Some(&[1, 1, 1, 255][..])
    );
    assert_eq!(
        b.state().unwrap().images[0].pixels.data.as_deref(),
        Some(&[2, 2, 2][..])
    );
}

#[test]
fn pending_until_matching_payload() {
    let [original, _] = decode(&golden!("placed"));
    let storage = original.storage().unwrap().unwrap();
    let mut g = Graphics::default();
    assert!(g.storage().unwrap().is_none());
    assert!(g.payloads().is_empty());
    g.page(2, 4, false);
    g.read(8, &storage).unwrap();
    let mut payload = original.payloads().pop().unwrap();
    assert_eq!(
        g.read(9, &payload[..payload.len() - 1]),
        Err(Error::Truncated)
    );
    payload.push(0);
    assert!(g.read(9, &payload).is_err());
    payload.pop();
    payload[2] = 2;
    g.read(9, &payload).unwrap();
    assert_eq!(g.state().unwrap().images[0].pixels.data, None);
    payload[2] = 1;
    g.read(9, &payload).unwrap();
    payload[18] ^= 1;
    g.read(9, &payload).unwrap();
    g.finish().unwrap();
    assert_eq!(g, original);
}

#[test]
fn invalid_descriptors_and_bounds() {
    let [original, _] = decode(&golden!("placed"));
    let mut storage = original.storage().unwrap().unwrap();
    for n in 0..storage.len() {
        assert!(Graphics::default().read(8, &storage[..n]).is_err());
    }
    let mut g = Graphics::default();
    g.page(2, 4, false);
    storage[19 + 8..19 + 16].fill(255);
    g.read(8, &storage).unwrap();
    assert!(g.state().unwrap().images.is_empty());
    assert!(g.state().unwrap().placements.is_empty());
    storage[10..14].fill(255);
    assert!(Graphics::default().read(8, &storage).is_err());
}

use crate::snapshot_format::{Decoder, Progress, State};

fn records(mut bytes: &[u8]) -> Vec<(u16, &[u8])> {
    record::envelope(&mut bytes).unwrap();
    let mut records = vec![];
    while !bytes.is_empty() {
        records.push(record::read(&mut bytes).unwrap());
    }
    records
}

fn framed(records: &[(u16, &[u8])]) -> Vec<u8> {
    let mut bytes = record::ENVELOPE.to_vec();
    for &(tag, data) in records {
        record::write(&mut bytes, tag, data).unwrap();
    }
    bytes
}

#[test]
fn payload_positions_and_storage_key() {
    let original = golden!("history");
    let expected = State::decode(&original).unwrap();
    let mut other = records(&original);
    let payload = other.remove(other.iter().position(|r| r.0 == 9).unwrap());
    let ready = other.iter().position(|r| r.0 == 5).unwrap();
    for i in ready + 1..other.len() {
        let mut moved = other.clone();
        moved.insert(i, payload);
        let result = State::decode(&framed(&moved));
        if other[i].0 == 10 {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap(), expected);
        }
    }
    let storage = other.iter_mut().find(|r| r.0 == 8).unwrap();
    let mut wrong = storage.1.to_vec();
    wrong[0] = 1;
    storage.1 = &wrong;
    assert_eq!(
        State::decode(&framed(&other)),
        Err(Error::Invalid("storage screen"))
    );
}

#[test]
fn image_progress_and_unknown_records() {
    let bytes = golden!("placed");
    let mut input = &bytes[..];
    let mut decoder = Decoder::ready(&mut input, 0).unwrap();
    let pixels = |d: &Decoder| {
        d.state().screens[0].graphics.state().unwrap().images[0]
            .pixels
            .clone()
    };
    assert_eq!(
        pixels(&decoder),
        Pixels {
            len: 256,
            data: None
        }
    );
    assert_eq!(
        decoder.advance(&mut input).unwrap(),
        Some(Progress::Image { key: 0 })
    );
    assert_eq!(pixels(&decoder).data.unwrap().len(), 256);
    assert_eq!(decoder.advance(&mut input).unwrap(), None);
    let unknown = fixture(include_str!("../testdata/unknown-records-v1.hex"));
    let known = records(&unknown)
        .into_iter()
        .filter(|r| (1..=10).contains(&r.0))
        .collect::<Vec<_>>();
    assert_eq!(
        State::decode(&unknown).unwrap(),
        State::decode(&framed(&known)).unwrap()
    );
}
