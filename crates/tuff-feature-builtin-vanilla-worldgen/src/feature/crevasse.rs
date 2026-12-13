//! `minecraft:crevasse`: the winding, water-filled cracks of the ice caves
//! biome. Carves a branching footprint of surface columns and fills the
//! bottom of each with the configured fluid/block.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tuff_vanilla_data::block::Facing;
use tuff_vanilla_data::{Block, BlockState};

use crate::feature::level::Region;
use crate::feature::predicate::{BlockPredicate, step};
use crate::feature::provider::StateProvider;
use crate::feature::{Feature, OwnedIntProvider, PlaceContext, Registry};
use crate::json::obj;
use tuff_item::random::{RandomSource, WorldgenRandom};
use tuff_world_model::BlockPos;
use tuff_world_model::chunk::is_air;

const HORIZONTAL: [Facing; 4] = [Facing::North, Facing::East, Facing::South, Facing::West];

pub fn register(registry: &mut Registry) {
    registry.register("minecraft:crevasse", |r, v| {
        let o = obj(
            v,
            &[
                "acceptable_barrier",
                "carvable_blocks",
                "carve_depth",
                "column_surface_search_range",
                "cursor_surface_search_range",
                "fill_block",
                "fill_depth",
                "max_length",
                "max_width",
                "min_footprint",
                "surface_block",
                "tapering",
                "turn_factor",
                "twistiness",
            ],
            "crevasse",
        )?;
        Ok(Arc::new(Crevasse {
            max_width: o.i32("max_width")?,
            max_length: o.i32("max_length")?,
            min_footprint: o.i32("min_footprint")?,
            cursor_surface_search_range: o.i32("cursor_surface_search_range")?,
            column_surface_search_range: o.i32("column_surface_search_range")?,
            twistiness: o.f32("twistiness")?,
            tapering: o.f32("tapering")?,
            turn_factor: o.f32("turn_factor")?,
            carve_depth: OwnedIntProvider::parse(o.req("carve_depth")?)?,
            fill_depth: OwnedIntProvider::parse(o.req("fill_depth")?)?,
            surface_block: StateProvider::parse(r, o.req("surface_block")?)?,
            fill_block: StateProvider::parse(r, o.req("fill_block")?)?,
            carvable: BlockPredicate::parse(o.req("carvable_blocks")?)?,
            acceptable_barrier: BlockPredicate::parse(o.req("acceptable_barrier")?)?,
        }))
    });
}

struct Crevasse {
    max_width: i32,
    max_length: i32,
    min_footprint: i32,
    cursor_surface_search_range: i32,
    column_surface_search_range: i32,
    twistiness: f32,
    tapering: f32,
    turn_factor: f32,
    carve_depth: OwnedIntProvider,
    fill_depth: OwnedIntProvider,
    surface_block: Arc<StateProvider>,
    fill_block: Arc<StateProvider>,
    carvable: BlockPredicate,
    acceptable_barrier: BlockPredicate,
}

#[derive(Clone, Copy)]
struct Surface {
    pos: BlockPos,
    block: BlockState,
}

#[derive(Clone, Copy)]
struct Column {
    surface: BlockPos,
    original: BlockState,
    depth: i32,
}

impl Column {
    fn bottom_y(self) -> i32 {
        self.surface.y - self.depth
    }

    fn contains_y(self, y: i32) -> bool {
        y >= self.bottom_y() && y <= self.surface.y
    }
}

/// `ChunkPos.pack(x, z)` as the game's map keys use it (block coordinates are
/// packed the same way here).
fn pack(x: i32, z: i32) -> i64 {
    (x as i64 & 0xffff_ffff) | ((z as i64 & 0xffff_ffff) << 32)
}

impl Crevasse {
    fn would_expose_side_liquid(level: &Region, pos: BlockPos) -> bool {
        HORIZONTAL
            .iter()
            .any(|direction| !level.block(step(pos, *direction)).fluid_state().is_empty())
    }

    fn find_carvable_surface(
        &self,
        level: &mut Region,
        pos: BlockPos,
        range: i32,
    ) -> Option<Surface> {
        let start = BlockPos::new(pos.x, pos.y + range / 2, pos.z);
        let mut was_air = is_air(level.block(BlockPos::new(start.x, start.y + 1, start.z)));
        let min_y = level.min_y().max(start.y - range);
        let mut cursor = start;
        while cursor.y >= min_y {
            let state = level.block(cursor);
            if self.carvable.test(level, cursor) && was_air {
                return Some(Surface {
                    pos: cursor,
                    block: state,
                });
            }
            was_air = is_air(state);
            cursor.y -= 1;
        }
        None
    }

    fn has_steep_neighbor(&self, columns: &HashMap<i64, Column>, column: Column) -> bool {
        HORIZONTAL.iter().any(|direction| {
            let pos = step(column.surface, *direction);
            columns
                .get(&pack(pos.x, pos.z))
                .is_some_and(|neighbor| (column.surface.y - neighbor.surface.y).abs() > 1)
        })
    }

    fn remove_disconnected_columns(&self, columns: &mut HashMap<i64, Column>, origin: BlockPos) {
        let Some(origin_column) = columns.get(&pack(origin.x, origin.z)).copied() else {
            columns.clear();
            return;
        };
        if self.has_steep_neighbor(columns, origin_column) {
            columns.clear();
            return;
        }
        let mut connected = vec![origin_column];
        let mut visited = HashSet::new();
        visited.insert(pack(origin.x, origin.z));
        let mut index = 0;
        while index < connected.len() {
            let column = connected[index];
            for direction in HORIZONTAL {
                let pos = step(column.surface, direction);
                let Some(neighbor) = columns.get(&pack(pos.x, pos.z)).copied() else {
                    continue;
                };
                let key = pack(pos.x, pos.z);
                if visited.contains(&key) || self.has_steep_neighbor(columns, neighbor) {
                    continue;
                }
                connected.push(neighbor);
                visited.insert(key);
            }
            index += 1;
        }
        columns.clear();
        for column in connected {
            columns.insert(pack(column.surface.x, column.surface.z), column);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn append_branch_columns(
        &self,
        columns: &mut HashMap<i64, Column>,
        level: &mut Region,
        origin: BlockPos,
        length: i32,
        depth: i32,
        angle: f32,
        random: &mut WorldgenRandom,
    ) {
        let mut x = origin.x as f64;
        let mut z = origin.z as f64;
        let mut y = origin.y;
        let mut turn = 0.0f32;
        let mut angle = angle;
        for step_index in 0..length {
            x += (angle as f64).cos();
            z += (angle as f64).sin();
            let gaussian = random.next_gaussian() as f32;
            let chance = random.next_float();
            turn *= 0.5;
            turn += gaussian * chance * self.twistiness;
            angle += turn * self.turn_factor;
            let cursor_x = x.floor() as i32;
            let cursor_z = z.floor() as i32;
            let Some(surface) = self.find_carvable_surface(
                level,
                BlockPos::new(cursor_x, y, cursor_z),
                self.cursor_surface_search_range,
            ) else {
                continue;
            };
            let progress = step_index as f32 / length as f32;
            let taper = 1.0 - progress * self.tapering;
            let width = (self.max_width as f32 * 0.5 * taper).max(0.5);
            let width_sq = width * width;
            let column_depth = ((depth as f32 * taper) as i32).max(1);
            let radius = width.ceil() as i32;
            for bx in (cursor_x - radius)..=(cursor_x + radius) {
                for bz in (cursor_z - radius)..=(cursor_z + radius) {
                    let dx = bx - cursor_x;
                    let dz = bz - cursor_z;
                    if ((dx * dx + dz * dz) as f32) > width_sq {
                        continue;
                    }
                    let key = pack(bx, bz);
                    if columns.contains_key(&key) {
                        continue;
                    }
                    let Some(surface) = self.find_carvable_surface(
                        level,
                        BlockPos::new(bx, surface.pos.y, bz),
                        self.column_surface_search_range,
                    ) else {
                        continue;
                    };
                    let mut actual_depth = 1;
                    let mut at = BlockPos::new(surface.pos.x, surface.pos.y - 1, surface.pos.z);
                    while actual_depth < column_depth && self.carvable.test(level, at) {
                        at.y -= 1;
                        actual_depth += 1;
                    }
                    columns.insert(
                        key,
                        Column {
                            surface: surface.pos,
                            original: surface.block,
                            depth: actual_depth - 1,
                        },
                    );
                }
            }
            y = surface.pos.y;
        }
    }

    fn get_fill_level(columns: &HashMap<i64, Column>, origin_y: i32, fill_depth: i32) -> i32 {
        let lowest = columns
            .values()
            .min_by_key(|column| column.bottom_y())
            .expect("a non-empty footprint");
        (origin_y - fill_depth).min(lowest.surface.y - 1)
    }

    fn seal_external_sides(
        &self,
        level: &mut Region,
        columns: &HashMap<i64, Column>,
        column: Column,
        pos: BlockPos,
        barrier: Block,
    ) {
        for direction in HORIZONTAL {
            let neighbor = step(pos, direction);
            if self.acceptable_barrier.test(level, neighbor) {
                continue;
            }
            if let Some(other) = columns.get(&pack(neighbor.x, neighbor.z)) {
                if other.contains_y(pos.y) {
                    continue;
                }
            }
            if level.block(neighbor).block() == barrier {
                continue;
            }
            level.set_block(neighbor, column.original);
        }
    }

    fn seal_filled_bottom(
        &self,
        level: &mut Region,
        column: Column,
        pos: BlockPos,
        barrier: Block,
    ) {
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        if self.acceptable_barrier.test(level, below) || level.block(below).block() == barrier {
            return;
        }
        level.set_block(below, column.original);
    }

    fn carve_column(
        &self,
        level: &mut Region,
        columns: &HashMap<i64, Column>,
        column: Column,
        fill_level: i32,
        random: &mut WorldgenRandom,
    ) {
        let air = Block::Air.default_state();
        let bottom = column.bottom_y();
        let mut carved = false;
        let mut cursor = column.surface;
        while cursor.y >= bottom {
            let fill = self.fill_block.optional_state(level, random, cursor);
            let filled = fill.is_some() && cursor.y <= fill_level;
            if !filled && Self::would_expose_side_liquid(level, cursor) {
                break;
            }
            let state = if filled { fill.unwrap() } else { air };
            let barrier = state.block();
            self.seal_external_sides(level, columns, column, cursor, barrier);
            level.set_block(cursor, state);
            if filled && cursor.y == bottom {
                self.seal_filled_bottom(level, column, cursor, barrier);
            }
            carved = true;
            cursor.y -= 1;
        }
        if carved {
            if let Some(state) = self
                .surface_block
                .optional_state(level, random, column.surface)
            {
                level.set_block(column.surface, state);
            }
        }
    }
}

impl Feature for Crevasse {
    fn place(&self, ctx: &mut PlaceContext, origin: BlockPos) -> bool {
        let depth = self.carve_depth.sample(ctx.random);
        if origin.y <= ctx.level.min_y() + depth {
            return false;
        }
        let half_length = self.max_length / 2;
        let angle = ctx.random.next_float() * std::f32::consts::TAU;
        let fill_depth = self.fill_depth.sample(ctx.random);
        let mut columns = HashMap::new();
        for branch in 0..2 {
            self.append_branch_columns(
                &mut columns,
                ctx.level,
                origin,
                half_length,
                depth,
                angle + branch as f32 * std::f32::consts::PI,
                ctx.random,
            );
        }
        self.remove_disconnected_columns(&mut columns, origin);
        if columns.len() < self.min_footprint as usize {
            return false;
        }
        let fill_level = Self::get_fill_level(&columns, origin.y, fill_depth);
        let mut ordered: Vec<Column> = columns.values().copied().collect();
        ordered.sort_by_key(|column| (column.surface.x, column.surface.z));
        for column in ordered {
            self.carve_column(ctx.level, &columns, column, fill_level, ctx.random);
        }
        true
    }
}
