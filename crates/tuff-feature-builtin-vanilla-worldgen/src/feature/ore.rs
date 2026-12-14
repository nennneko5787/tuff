//! Ore blobs and scattered ores.

use std::sync::Arc;

use serde_json::Value;
use tuff_vanilla_data::BlockState;

use crate::feature::level::Region;
use crate::feature::predicate::{DIRECTIONS, RuleTest, step};
use crate::feature::{Feature, PlaceContext, Registry};
use crate::json::{self, Result, obj};
use crate::proto::HeightmapKind;
use tuff_core::mth;
use tuff_item::random::{RandomSource, WorldgenRandom};
use tuff_world_model::BlockPos;
use tuff_world_model::chunk::is_air;

pub fn register(registry: &mut Registry) {
    registry.register("minecraft:ore", |_, value| {
        Ok(Arc::new(Ore(OreConfig::parse(value)?)))
    });
    registry.register("minecraft:scattered_ore", |_, value| {
        Ok(Arc::new(ScatteredOre(OreConfig::parse(value)?)))
    });
}

struct OreConfig {
    targets: Vec<(RuleTest, BlockState)>,
    size: i32,
    discard_chance: f32,
}

impl OreConfig {
    fn parse(value: &Value) -> Result<Self> {
        let o = obj(
            value,
            &["targets", "size", "discard_chance_on_air_exposure"],
            "ore",
        )?;
        let mut targets = Vec::new();
        for target in o.list("targets")? {
            let t = obj(target, &["target", "state"], "ore target")?;
            targets.push((
                RuleTest::parse(t.req("target")?)?,
                json::block_state(t.req("state")?)?,
            ));
        }
        Ok(Self {
            targets,
            size: o.i32("size")?,
            discard_chance: o.f32_or("discard_chance_on_air_exposure", 0.0)?,
        })
    }

    fn can_place(
        &self,
        state: BlockState,
        level: &Region,
        random: &mut WorldgenRandom,
        test: &RuleTest,
        pos: BlockPos,
    ) -> bool {
        if test.test(state, pos, random) {
            return skip_air_check(random, self.discard_chance) || !adjacent_to_air(level, pos);
        }
        false
    }
}

fn adjacent_to_air(level: &Region, pos: BlockPos) -> bool {
    DIRECTIONS
        .iter()
        .any(|d| is_air(level.block(step(pos, *d))))
}

fn skip_air_check(random: &mut WorldgenRandom, discard: f32) -> bool {
    if discard <= 0.0 {
        return true;
    }
    discard < 1.0 && random.next_float() >= discard
}

struct Ore(OreConfig);

/// The box a blob may touch: its low corner and horizontal span.
struct Footprint {
    corner: [i32; 3],
    across: i32,
}

/// A ball of the blob: its centre and radius; a radius of zero marks a
/// ball swallowed by a bigger neighbour.
#[derive(Clone, Copy)]
struct Ball {
    centre: [f64; 3],
    radius: f64,
}

impl Ore {
    fn footprint(&self, origin: BlockPos) -> Footprint {
        let size = self.0.size as f32;
        let margin = (size / 8.0).ceil() as i32;
        let swell = ((size / 16.0 * 2.0 + 1.0) / 2.0).ceil() as i32;
        Footprint {
            corner: [
                origin.x - margin - swell,
                origin.y - 2 - swell,
                origin.z - margin - swell,
            ],
            across: 2 * (margin + swell),
        }
    }

    /// Lays `size` balls along the segment between `from` and `to`, fattest
    /// in the middle.
    fn balls(&self, random: &mut WorldgenRandom, from: [f64; 3], to: [f64; 3]) -> Vec<Ball> {
        let size = self.0.size;
        (0..size)
            .map(|i| {
                let t = i as f32 / size as f32;
                let along = |k: usize| from[k] + t as f64 * (to[k] - from[k]);
                let girth = random.next_double() * size as f64 / 16.0;
                let bulge = (mth::sin((std::f32::consts::PI * t) as f64) + 1.0) as f64;
                Ball {
                    centre: [along(0), along(1), along(2)],
                    radius: (bulge * girth + 1.0) / 2.0,
                }
            })
            .collect()
    }
}

/// Drops every ball that a later or earlier one fully contains, comparing
/// pairs in order so a dropped ball no longer swallows others.
fn drop_swallowed(balls: &mut [Ball], step_dist: f64, max_radius: f64) {
    for i in 0..balls.len().saturating_sub(1) {
        if balls[i].radius <= 0.0 {
            continue;
        }
        for j in i + 1..balls.len() {
            let other = balls[j].radius;
            if other <= 0.0 {
                continue;
            }
            let dist = (j - i) as f64 * step_dist;
            let dr = balls[i].radius - other;
            if dr * dr > dist * dist {
                if dr > 0.0 {
                    balls[j].radius = 0.0;
                } else {
                    balls[i].radius = 0.0;
                    break;
                }
            }
            if dist > max_radius {
                break;
            }
        }
    }
}

impl Feature for Ore {
    fn place(&self, ctx: &mut PlaceContext, origin: BlockPos) -> bool {
        let heading = ctx.random.next_float() * std::f32::consts::PI;
        let mut end_y = || (origin.y + ctx.random.next_int_bounded(3) - 2) as f64;
        let (from_y, to_y) = (end_y(), end_y());
        let footprint = self.footprint(origin);
        if !reaches_ground(ctx.level, footprint.corner, footprint.across) {
            return false;
        }
        let half_length = (self.0.size as f32 / 8.0) as f64;
        let (dx, dz) = (
            libm::sin(heading as f64) * half_length,
            libm::cos(heading as f64) * half_length,
        );
        let (ox, oz) = (origin.x as f64, origin.z as f64);
        let from = [ox + dx, from_y, oz + dz];
        let to = [ox - dx, to_y, oz - dz];
        let mut balls = self.balls(ctx.random, from, to);
        let step_dist =
            ((to[0] - from[0]).powi(2) + (to[1] - from[1]).powi(2) + (to[2] - from[2]).powi(2))
                .sqrt()
                / self.0.size as f64;
        let max_radius = balls.iter().map(|b| b.radius).fold(0.0, f64::max);
        drop_swallowed(&mut balls, step_dist, max_radius);
        self.fill(ctx, &balls, &footprint)
    }
}

/// Whether the blob's footprint holds a column whose ocean floor is at or
/// above the blob's lowest layer; only then can it place anything.
pub(crate) fn reaches_ground(
    level: &mut Region,
    [x_start, y_start, z_start]: [i32; 3],
    size_xz: i32,
) -> bool {
    if level
        .ocean_floor_ceiling()
        .is_some_and(|ceiling| y_start > ceiling)
    {
        return false;
    }
    for x in x_start..x_start + size_xz {
        for z in z_start..z_start + size_xz {
            if y_start <= level.height(HeightmapKind::OceanFloorWg, x, z) {
                return true;
            }
        }
    }
    false
}

impl Ore {
    fn fill(&self, ctx: &mut PlaceContext, balls: &[Ball], footprint: &Footprint) -> bool {
        let [x_start, _, z_start] = footprint.corner;
        let across = footprint.across;
        let grid_max_x = x_start + across - 1;
        let grid_max_z = z_start + across - 1;
        let mut column_min = vec![i32::MAX; (across * across) as usize];
        let mut column_max = vec![i32::MIN; (across * across) as usize];
        let (min_y, max_y) = (ctx.level.min_y(), ctx.level.max_y());
        for ball in balls.iter().filter(|b| b.radius > 0.0) {
            let [xx, yy, zz] = ball.centre;
            let r = ball.radius;
            let r_sq = r * r;
            let x_min = ((xx - r).floor() as i32).max(x_start);
            let z_min = ((zz - r).floor() as i32).max(z_start);
            let x_max = ((xx + r).floor() as i32).clamp(x_min, grid_max_x);
            let z_max = ((zz + r).floor() as i32).clamp(z_min, grid_max_z);
            for x in x_min..=x_max {
                let dx = x as f64 + 0.5 - xx;
                let after_x = r_sq - dx * dx;
                if after_x <= 0.0 {
                    continue;
                }
                for z in z_min..=z_max {
                    let dz = z as f64 + 0.5 - zz;
                    let after_z = after_x - dz * dz;
                    if after_z <= 0.0 {
                        continue;
                    }
                    let half = after_z.sqrt();
                    let low = ((yy - 0.5 - half).floor() as i32 + 1).max(min_y);
                    let high = ((yy - 0.5 + half).ceil() as i32 - 1).min(max_y);
                    if low > high {
                        continue;
                    }
                    let index = ((x - x_start) * across + (z - z_start)) as usize;
                    column_min[index] = column_min[index].min(low);
                    column_max[index] = column_max[index].max(high);
                }
            }
        }
        let mut any = false;
        for x in x_start..=grid_max_x {
            for z in z_start..=grid_max_z {
                let index = ((x - x_start) * across + (z - z_start)) as usize;
                let low = column_min[index];
                if low == i32::MAX {
                    continue;
                }
                for y in low..=column_max[index] {
                    let pos = BlockPos::new(x, y, z);
                    if !ctx.level.is_within_write_zone(pos) {
                        continue;
                    }
                    let found = ctx.level.block(pos);
                    let hit = self.0.targets.iter().find(|(test, _)| {
                        self.0.can_place(found, ctx.level, ctx.random, test, pos)
                    });
                    if let Some(&(_, ore)) = hit {
                        ctx.level.set_block_raw(pos, ore);
                        any = true;
                    }
                }
            }
        }
        any
    }
}

struct ScatteredOre(OreConfig);

fn axis_offset(random: &mut WorldgenRandom, max: i32) -> i32 {
    java_round((random.next_float() - random.next_float()) * max as f32)
}

pub fn java_round(v: f32) -> i32 {
    (v as f64 + 0.5).floor() as i32
}

impl Feature for ScatteredOre {
    fn place(&self, ctx: &mut PlaceContext, origin: BlockPos) -> bool {
        let tries = ctx.random.next_int_bounded(self.0.size + 1);
        for i in 0..tries {
            let max = i.min(7);
            let dx = axis_offset(ctx.random, max);
            let dy = axis_offset(ctx.random, max);
            let dz = axis_offset(ctx.random, max);
            let pos = BlockPos::new(origin.x + dx, origin.y + dy, origin.z + dz);
            let state = ctx.level.block(pos);
            for (test, ore) in &self.0.targets {
                if self.0.can_place(state, ctx.level, ctx.random, test, pos) {
                    ctx.level.set_block(pos, *ore);
                    break;
                }
            }
        }
        true
    }
}
