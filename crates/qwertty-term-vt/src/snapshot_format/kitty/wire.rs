//! Fixed-size fields in snapshot.ksy order. This never reads native struct
//! layouts; in particular the placement key is exactly nine bytes on wire.
use super::{Error, Result};

pub(super) fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (bytes, rest) = input.split_at_checked(n).ok_or(Error::Truncated)?;
    *input = rest;
    Ok(bytes)
}

pub(super) trait Wire: Sized {
    fn read(input: &mut &[u8]) -> Result<Self>;
    #[cfg(test)]
    fn write(&self, out: &mut Vec<u8>);
}

macro_rules! integer {
    ($ty:ty) => {
        impl Wire for $ty {
            fn read(input: &mut &[u8]) -> Result<Self> {
                let (bytes, rest) = input.split_first_chunk().ok_or(Error::Truncated)?;
                *input = rest;
                Ok(Self::from_le_bytes(*bytes))
            }
            #[cfg(test)]
            fn write(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
        }
    };
}

integer!(u8);
integer!(u16);
integer!(u32);
integer!(i32);
integer!(u64);

macro_rules! fields {
    ($name:ident { $($field:ident: $ty:ty),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub struct $name { $( pub $field: $ty, )+ }
        impl Wire for $name {
            fn read(input:&mut &[u8]) -> Result<Self> {
                Ok(Self { $($field: <$ty>::read(input)?,)+ })
            }
            #[cfg(test)]
            fn write(&self,out:&mut Vec<u8>) { $(self.$field.write(out);)+ }
        }
    };
}

fields!(ImageInfo {
    id: u32,
    number: u32,
    width: u32,
    height: u32,
    format: u8
});
fields!(PlacementKey {
    image_id: u32,
    tag: u8,
    id: u32
});
fields!(Geometry {
    x_offset: u32,
    y_offset: u32,
    source_x: u32,
    source_y: u32,
    source_width: u32,
    source_height: u32,
    columns: u32,
    rows: u32,
    z: i32,
});
fields!(Response {
    id: u32,
    image_number: u32,
    placement_id: u32,
    frame: u32
});
fields!(Display {
    image_id: u32,
    image_number: u32,
    placement_id: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    x_offset: u32,
    y_offset: u32,
    columns: u32,
    rows: u32,
    cursor_movement: u8,
    virtual_placement: u8,
    parent_id: u32,
    parent_placement_id: u32,
    horizontal_offset: i32,
    vertical_offset: i32,
    z: i32,
});
fields!(FrameLoad {
    format: u8,
    medium: u8,
    width: u32,
    height: u32,
    size: u32,
    offset: u32,
    image_id: u32,
    image_number: u32,
    placement_id: u32,
    compression: u8,
    more_chunks: u8,
    usage: u32,
    x: u32,
    y: u32,
    create_frame: u32,
    edit_frame: u32,
    gap_ms: i32,
    composition_mode: u8,
    background: u32,
});
