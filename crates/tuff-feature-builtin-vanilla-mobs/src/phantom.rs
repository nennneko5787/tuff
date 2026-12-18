//! Phantoms: they fly, circling an anchor point in the sky until they take
//! a player as a target, then alternate between circling above it and
//! swooping down to bite. Natural spawning (insomnia-driven, above
//! sleepless players at night) lives in `region/phantoms.rs`.

use rand::Rng;
use rand::rngs::StdRng;
use tuff_vanilla_data::entity::Heightmap;
use tuff_vanilla_data::registry::{Attribute, EntityType, SoundEvent};

use super::control::MoveStyle;
use super::goal::{Flags, Goal, GoalSelector, reduced_delay};
use super::goals::FaceVelocity;
use super::physics::{block_pos, inflate, intersects};
use super::target::{TargetView, view};
use super::{MobCore, MobSounds, Species};
use tuff_core::protocol::play::MetadataValue;
use tuff_core::world::entity::{TickContext, take_number};
use tuff_nbt::{Compound, Tag};
use tuff_world_model::BlockPos;

/// Entity data after the shared fields: its size (0..=64), which scales its
/// attack damage; natural spawns always use 0. Phantoms are not ageable,
/// so the baby/age-locked slots the shared core would otherwise claim
/// (16/17) are free, and the dumped layout puts this at the first of them.
const SIZE: u8 = super::data::BABY;

const SWOOP_TOUCH_MARGIN: f64 = 0.2;
const CIRCLE_REACHED_SQ: f64 = 4.0;
const CIRCLE_SPEED: f64 = 0.6;
const SWEEP_SPEED: f64 = 0.8;
/// Ticks the strategy goal waits before its first swoop once it has a
/// target.
const FIRST_SWEEP_DELAY: i32 = 10;

#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum Phase {
    #[default]
    Circle,
    Swoop,
}

const CAT_FEAR_RANGE: f64 = 16.0;
const CAT_SEARCH_INTERVAL: u64 = 20;

/// The phantom's target goal: every 60 ticks (after a 20-tick initial
/// delay) it scans the 16x64x16 box around itself for the highest valid
/// player, and keeps a target only while it can still attack and see it.
#[derive(Debug)]
struct PhantomTarget {
    next_scan_tick: i32,
    found: Option<i32>,
}

impl Default for PhantomTarget {
    fn default() -> Self {
        Self {
            next_scan_tick: reduced_delay(20),
            found: None,
        }
    }
}

fn phantom_can_attack(mob: &MobCore, target: &TargetView, cx: &TickContext) -> bool {
    target.alive
        && !(target.is_player() && (target.creative || target.invulnerable))
        && mob.can_attack(target, cx)
        && !mob.allied_to(target, cx)
        && mob.has_line_of_sight(target, cx)
}

fn contains_point(bounds: [f64; 6], point: [f64; 3]) -> bool {
    point[0] >= bounds[0]
        && point[0] < bounds[3]
        && point[1] >= bounds[1]
        && point[1] < bounds[4]
        && point[2] >= bounds[2]
        && point[2] < bounds[5]
}

impl Goal for PhantomTarget {
    fn flags(&self) -> Flags {
        Flags::TARGET
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if self.next_scan_tick > 0 {
            self.next_scan_tick -= 1;
            return false;
        }
        self.next_scan_tick = reduced_delay(60);
        let area = inflate(mob.bounds(), [16.0, 64.0, 16.0]);
        let mut candidates: Vec<TargetView> = cx
            .players
            .iter()
            .filter(|player| contains_point(area, player.position))
            .filter(|player| {
                let target = TargetView::of_player(*player);
                mob.targetable_within(&target, 64.0, player.visibility(mob.kind()), true, cx)
            })
            .map(TargetView::of_player)
            .collect();
        candidates.sort_by(|a, b| b.position[1].total_cmp(&a.position[1]));
        for target in candidates {
            if phantom_can_attack(mob, &target, cx) {
                self.found = Some(target.id);
                return true;
            }
        }
        false
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        mob.target
            .and_then(|id| view(cx, id))
            .is_some_and(|target| phantom_can_attack(mob, &target, cx))
    }

    fn start(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        mob.target = self.found.take();
    }
}

/// Circles an anchor point (its spawn point, or above its target once it
/// has one) and swoops down to bite when it decides to, all in one goal
/// since this framework's goals only see the shared `MobCore`, not a
/// species' own state; vanilla splits this into three goals that share
/// state on the entity itself.
#[derive(Debug)]
struct PhantomAttack {
    phase: Phase,
    strategy_active: bool,
    circle_started: bool,
    next_sweep: i32,
    anchor: Option<BlockPos>,
    move_target: [f64; 3],
    angle: f32,
    distance: f32,
    height: f32,
    clockwise: f32,
    cat_search_tick: u64,
    scared_of_cat: bool,
}

impl Default for PhantomAttack {
    fn default() -> Self {
        Self {
            phase: Phase::Circle,
            strategy_active: false,
            circle_started: false,
            next_sweep: reduced_delay(FIRST_SWEEP_DELAY),
            anchor: None,
            move_target: [0.0; 3],
            angle: 0.0,
            distance: 5.0,
            height: 0.0,
            clockwise: 1.0,
            cat_search_tick: 0,
            scared_of_cat: false,
        }
    }
}

impl PhantomAttack {
    fn select_next(&mut self, mob: &MobCore) {
        let anchor = match self.anchor {
            Some(anchor) => anchor,
            None => {
                let anchor = block_pos(mob.base.position);
                self.anchor = Some(anchor);
                anchor
            }
        };
        self.angle += self.clockwise * 15.0_f32.to_radians();
        let (ax, ay, az) = (
            f64::from(anchor.x),
            f64::from(anchor.y),
            f64::from(anchor.z),
        );
        self.move_target = [
            ax + f64::from(self.distance * self.angle.cos()),
            ay + f64::from(self.height - 4.0),
            az + f64::from(self.distance * self.angle.sin()),
        ];
    }

    fn circle_start(&mut self, mob: &MobCore, cx: &mut TickContext) {
        self.distance = 5.0 + cx.rng.r#gen::<f32>() * 10.0;
        self.height = -4.0 + cx.rng.r#gen::<f32>() * 9.0;
        self.clockwise = if cx.rng.r#gen::<bool>() { 1.0 } else { -1.0 };
        self.select_next(mob);
        self.circle_started = true;
    }

    fn tick_circle(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        if cx.rng.gen_range(0..reduced_delay(350)) == 0 {
            self.height = cx.rng.r#gen::<f32>() * 9.0 - 4.0;
        }
        if cx.rng.gen_range(0..reduced_delay(250)) == 0 {
            self.distance += 1.0;
            if self.distance > 15.0 {
                self.distance = 5.0;
                self.clockwise = -self.clockwise;
            }
        }
        if cx.rng.gen_range(0..reduced_delay(450)) == 0 {
            self.angle = cx.rng.r#gen::<f32>() * std::f32::consts::TAU;
            self.select_next(mob);
        }
        if mob.distance_sq(self.move_target) < CIRCLE_REACHED_SQ {
            self.select_next(mob);
        }
        let pos = block_pos(mob.base.position);
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
        let empty = |pos: BlockPos| (cx.block)(pos).is_none_or(tuff_world_model::chunk::is_air);
        if self.move_target[1] < mob.base.position[1] && !empty(below) {
            self.height = self.height.max(1.0);
            self.select_next(mob);
        }
        if self.move_target[1] > mob.base.position[1] && !empty(above) {
            self.height = self.height.min(-1.0);
            self.select_next(mob);
        }
        mob.movement.set_wanted(self.move_target, CIRCLE_SPEED);
    }

    fn set_anchor_above_target(&mut self, target: &TargetView, cx: &mut TickContext) {
        if self.anchor.is_none() {
            return;
        }
        let base = block_pos(target.position);
        let sea_level = cx.shared.dimension(cx.dimension).sea_level();
        let mut y = base.y + 20 + cx.rng.gen_range(0..20);
        if y < sea_level {
            y = sea_level + 1;
        }
        self.anchor = Some(BlockPos::new(base.x, y, base.z));
    }

    fn strategy_start(&mut self, target: &TargetView, cx: &mut TickContext) {
        self.strategy_active = true;
        self.next_sweep = reduced_delay(FIRST_SWEEP_DELAY);
        self.phase = Phase::Circle;
        self.set_anchor_above_target(target, cx);
    }

    fn strategy_stop(&mut self, cx: &mut TickContext) {
        self.strategy_active = false;
        if let Some(anchor) = self.anchor {
            let top = super::spawning::heightmap_top(
                Heightmap::MotionBlocking,
                anchor.x,
                anchor.z,
                cx.max_y,
                cx.min_y,
                cx.block,
            );
            self.anchor = Some(BlockPos::new(
                anchor.x,
                top + 10 + cx.rng.gen_range(0..20),
                anchor.z,
            ));
        }
    }

    fn stop_sweep(&mut self, mob: &mut MobCore) {
        mob.target = None;
        self.phase = Phase::Circle;
        self.circle_started = false;
    }

    fn tick_sweep(&mut self, mob: &mut MobCore, target: Option<&TargetView>, cx: &mut TickContext) {
        let Some(target) = target else {
            self.stop_sweep(mob);
            return;
        };
        if target.is_player() && (target.creative || target.invulnerable) {
            self.stop_sweep(mob);
            return;
        }
        if mob.tick_count > self.cat_search_tick {
            self.cat_search_tick = mob.tick_count + CAT_SEARCH_INTERVAL;
            self.scared_of_cat = cat_nearby(mob, cx);
        }
        if self.scared_of_cat {
            self.stop_sweep(mob);
            return;
        }
        self.move_target = [
            target.position[0],
            target.bounds[1] + (target.bounds[4] - target.bounds[1]) * 0.5,
            target.position[2],
        ];
        mob.movement.set_wanted(self.move_target, SWEEP_SPEED);
        if intersects(
            inflate(mob.bounds(), [SWOOP_TOUCH_MARGIN; 3]),
            target.bounds,
        ) {
            self.phase = Phase::Circle;
            self.circle_started = false;
            if mob.has_line_of_sight(target, cx) {
                mob.hurt_target(target, cx);
                if !mob.base.silent {
                    mob.sound(SoundEvent::EntityPhantomBite, 1.0, 1.0, cx);
                }
            }
            mob.target = None;
        } else if mob.body.horizontal_collision || mob.hurt_time > 0 {
            self.stop_sweep(mob);
        }
    }
}

fn cat_nearby(mob: &MobCore, cx: &TickContext) -> bool {
    let area = inflate(mob.bounds(), [CAT_FEAR_RANGE; 3]);
    cx.entities.iter().any(|e| {
        e.kind == EntityType::Cat && e.living.is_some_and(|l| l.alive) && intersects(area, e.bounds)
    })
}

impl Goal for PhantomAttack {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, _mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        true
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let target = mob.target_view(cx).filter(|t| t.alive);
        let strategy_ok = target
            .as_ref()
            .is_some_and(|t| phantom_can_attack(mob, t, cx));
        if strategy_ok && !self.strategy_active {
            self.strategy_active = true;
            self.next_sweep = reduced_delay(FIRST_SWEEP_DELAY);
            self.phase = Phase::Circle;
            if let Some(target) = target.as_ref() {
                self.set_anchor_above_target(target, cx);
            }
        }
        if !strategy_ok && self.strategy_active {
            self.strategy_stop(cx);
        }
        if strategy_ok && self.phase == Phase::Circle {
            self.next_sweep -= 1;
            if self.next_sweep <= 0 {
                self.phase = Phase::Swoop;
                if let Some(target) = target.as_ref() {
                    self.set_anchor_above_target(target, cx);
                }
                self.next_sweep = reduced_delay((8 + cx.rng.gen_range(0..4)) * 20);
                let pitch = 0.95 + cx.rng.r#gen::<f32>() * 0.1;
                mob.sound(SoundEvent::EntityPhantomSwoop, 10.0, pitch, cx);
                if !self.circle_started {
                    self.circle_start(mob, cx);
                }
                self.tick_circle(mob, cx);
                self.circle_started = false;
                return;
            }
        }
        match self.phase {
            Phase::Circle => {
                if !self.circle_started {
                    self.circle_start(mob, cx);
                }
                self.tick_circle(mob, cx);
            }
            Phase::Swoop => self.tick_sweep(mob, target.as_ref(), cx),
        }
    }
}

#[derive(Debug, Default)]
pub struct Phantom {
    size: u8,
}

impl Phantom {
    fn set_size(&mut self, core: &mut MobCore, size: i32) {
        let size = size.clamp(0, 64) as u8;
        if self.size == size {
            return;
        }
        self.size = size;
        core.size_scale = 1.0 + 0.15_f32 * f32::from(size);
        core.refresh_size();
        core.set_attribute_base(Attribute::AttackDamage, 6.0 + f64::from(size));
    }
}

impl Species for Phantom {
    fn create(_rng: &mut StdRng) -> Self {
        Self::default()
    }

    fn configure(core: &mut MobCore) {
        core.make_monster();
        core.xp_reward = 5;
        core.move_style = MoveStyle::Float { duration: 0 };
        let mut goals = GoalSelector::default();
        goals.add(1, PhantomTarget::default());
        goals.add(1, PhantomAttack::default());
        goals.add(1, FaceVelocity);
        core.goals = goals;
    }

    fn load(&mut self, core: &mut MobCore, nbt: &mut Compound) {
        let anchor = nbt
            .get_int_array("anchor_pos")
            .and_then(|v| (v.len() == 3).then(|| BlockPos::new(v[0], v[1], v[2])));
        nbt.remove("anchor_pos");
        if let Some(goal) = core.goals.find_mut::<PhantomAttack>() {
            goal.anchor = anchor;
        }
        let size = take_number(nbt, "size").map_or(0, |v| v as i32);
        self.set_size(core, size);
    }

    fn save(&self, core: &MobCore, out: &mut Compound) {
        if let Some(anchor) = core
            .goals
            .find::<PhantomAttack>()
            .and_then(|goal| goal.anchor)
        {
            out.insert(
                "anchor_pos",
                Tag::IntArray(vec![anchor.x, anchor.y, anchor.z]),
            );
        }
        out.insert("size", i32::from(self.size));
    }

    fn metadata(&self, _core: &MobCore) -> Vec<(u8, MetadataValue)> {
        vec![(SIZE, MetadataValue::VarInt(i32::from(self.size)))]
    }

    fn sounds(&self, _core: &MobCore) -> MobSounds {
        MobSounds {
            ambient: Some(SoundEvent::EntityPhantomAmbient),
            hurt: Some(SoundEvent::EntityPhantomHurt),
            death: Some(SoundEvent::EntityPhantomDeath),
            step: None,
            volume: 1.0,
        }
    }

    fn finalize_spawn(&mut self, core: &mut MobCore, _cx: &mut TickContext) {
        // Vanilla always resets a freshly spawned phantom's size to 0 and
        // puts its anchor five blocks above where it spawned.
        let pos = block_pos(core.base.position);
        if let Some(goal) = core.goals.find_mut::<PhantomAttack>() {
            goal.anchor = Some(BlockPos::new(pos.x, pos.y + 5, pos.z));
        }
        self.set_size(core, 0);
    }
}

pub fn register(registry: &mut tuff_core::world::entity::Registry) {
    registry.register(EntityType::Phantom, super::load::<Phantom>);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tuff_core::watchdog]
    #[test]
    fn phantom_data_indices_match_the_dumped_layout() {
        let varint = MetadataValue::VarInt(0).type_id() as u8;
        let layout = EntityType::Phantom.data_layout();
        assert_eq!(layout.len(), SIZE as usize + 1);
        assert_eq!(layout[SIZE as usize], varint);
    }

    fn cat_at(x: f64) -> tuff_core::world::entity::EntitySummary {
        use tuff_core::world::entity::{EntitySummary, LivingSummary};
        EntitySummary {
            id: 9,
            uuid: 9,
            kind: EntityType::Cat,
            position: [x, 64.0, 0.5],
            velocity: [0.0; 3],
            yaw: 0.0,
            bounds: [x - 0.3, 64.0, 0.2, x + 0.3, 64.7, 0.8],
            living: Some(LivingSummary {
                unpushable: false,
                alive: true,
                target: None,
                age: 0,
                in_love: false,
                panicking: false,
                eye_height: 0.5,
                in_water: false,
                seen_as_enemy: true,
                enemy: false,
                health: 10.0,
                tamed: false,
                owner: None,
                chasing: None,
                knockback_resistance: 0.0,
            }),
            pickable: true,
            item: None,
            vehicle: None,
            carries: false,
            ominous_banner: false,
            blue_sheep: false,
        }
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_cat_within_sixteen_blocks_scares_a_phantom_off_its_swoop() {
        crate::tests::with_entities(&[cat_at(10.5)], |core, cx| {
            core.base.position = [0.5, 64.0, 0.5];
            assert!(cat_nearby(core, cx));
        });
        crate::tests::with_entities(&[cat_at(30.5)], |core, cx| {
            core.base.position = [0.5, 64.0, 0.5];
            assert!(!cat_nearby(core, cx));
        });
    }
}
