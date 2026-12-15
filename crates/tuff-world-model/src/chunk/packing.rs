use super::*;

pub(super) fn palette<T: Copy + PartialEq>(values: impl Iterator<Item = T>) -> (Vec<T>, Vec<u16>) {
    let mut palette: Vec<T> = Vec::new();
    let mut last: Option<(T, u16)> = None;
    let indices = values
        .map(|value| {
            if let Some((prev, index)) = last
                && prev == value
            {
                return index;
            }
            let index = match palette.iter().position(|p| *p == value) {
                Some(index) => index as u16,
                None => {
                    palette.push(value);
                    (palette.len() - 1) as u16
                }
            };
            last = Some((value, index));
            index
        })
        .collect();
    (palette, indices)
}

pub(super) fn write_packed(out: &mut PacketWriter, bits: u32, values: impl Iterator<Item = u64>) {
    for word in pack(bits, values) {
        out.write_long(word as i64);
    }
}

/// The three packed chunk heightmaps, world surface, motion blocking and
/// motion blocking without leaves.
pub(super) fn heightmaps(chunk: &Chunk) -> [Vec<u64>; 3] {
    let leaves = tuff_vanilla_data::growth::block_tag("minecraft:leaves");
    let min_y = chunk.shape.min_y;
    let bits = chunk.shape.heightmap_bits();
    // One top-down pass per column finds all three: the surface only needs
    // the first non-air block, the two motion blocking maps the first
    // blocking block (and the first one not leaves for the no-leaves
    // variant).
    let mut surface_heights = [0u64; 256];
    let mut motion_heights = [0u64; 256];
    let mut no_leaves_heights = [0u64; 256];
    for column in 0..256 {
        let x = (column & 15) as i32;
        let z = (column >> 4) as i32;
        let mut surface = None;
        let mut motion = None;
        let mut no_leaves = None;
        'sections: for (index, section) in chunk.sections.iter().enumerate().rev() {
            if section.is_empty() {
                continue;
            }
            let base = chunk.shape.section_base(index);
            for local_y in (0..16).rev() {
                let i = ((local_y as usize) << 8) | (((z & 15) as usize) << 4) | (x & 15) as usize;
                let state = section.get(i);
                if surface.is_none() && !is_air(state) {
                    surface = Some(base + local_y);
                }
                let blocks = blocks_motion(state) || is_fluid(state);
                if motion.is_none() && blocks {
                    motion = Some(base + local_y);
                }
                if no_leaves.is_none() && blocks && !leaves.contains(&state.block()) {
                    no_leaves = Some(base + local_y);
                }
                if surface.is_some() && motion.is_some() && no_leaves.is_some() {
                    break 'sections;
                }
            }
        }
        let height = |y: Option<i32>| y.map_or(0, |y| (y - min_y + 1) as u64);
        surface_heights[column] = height(surface);
        motion_heights[column] = height(motion);
        no_leaves_heights[column] = height(no_leaves);
    }
    [
        pack(bits, surface_heights.into_iter()),
        pack(bits, motion_heights.into_iter()),
        pack(bits, no_leaves_heights.into_iter()),
    ]
}

/// Packs values into longs without splitting any value across two longs.
pub fn pack(bits: u32, values: impl Iterator<Item = u64>) -> Vec<u64> {
    let per_long = (64 / bits) as usize;
    let mut words = Vec::new();
    for (i, value) in values.enumerate() {
        let shift = (i % per_long) as u32 * bits;
        if shift == 0 {
            words.push(0);
        }
        *words.last_mut().unwrap() |= value << shift;
    }
    words
}

/// Inverse of [`pack`]. Returns `None` if `words` has the wrong length.
pub fn unpack(bits: u32, count: usize, words: &[i64]) -> Option<Vec<u64>> {
    let per_long = (64 / bits) as usize;
    if words.len() != count.div_ceil(per_long) {
        return None;
    }
    let mask = (1u64 << bits) - 1;
    Some(
        (0..count)
            .map(|i| (words[i / per_long] as u64 >> ((i % per_long) as u32 * bits)) & mask)
            .collect(),
    )
}
