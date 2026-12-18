//! Bees: fly, pollinate flowers, breed on flowers, and sting whoever hurts
//! them (then die soon after), go into hives (see `hive`), and grow the
//! crops under them from carried nectar.

use rand::Rng;
use rand::rngs::StdRng;
use tuff_vanilla_data::registry::{EntityType, MobEffect, SoundEvent};
use tuff_vanilla_data::{Block, damage_type, tag};

use super::attack::MeleeAttack;
use super::control::MoveStyle;
use super::goal::{Flags, Goal, GoalSelector};
use super::goals::{Breed, Float, FollowParent, Tempt};
use super::navigation::NavKind;
use super::physics::block_pos;
use super::target::{HurtByTarget, NearestAttackablePlayer, ResetUniversalAnger};
use super::{MobCore, MobSounds, Species, data};
use tuff_core::protocol::play::MetadataValue;
use tuff_core::world::effects::ActiveEffect;
use tuff_core::world::entity::{Effect, TickContext, take, take_bool, take_number};
use tuff_core::world::player::Difficulty;
use tuff_item::item::ItemStack;
use tuff_nbt::{Compound, Tag};
use tuff_world_model::BlockPos;

const FLAG_ROLLING: i8 = 0x02;
const FLAG_STUNG: i8 = 0x04;
const FLAG_NECTAR: i8 = 0x08;
const ANGER_TIME: u8 = data::SPECIES + 1;

/// Ticks after stinging before the bee dies (matches the game's constant).
const STING_DEATH_TICKS: i32 = 1200;
/// Ticks a bee can carry nectar without a hive to bring it to.
const NECTAR_TIMEOUT: i32 = 3600;
const DROWN_TICKS: i32 = 20;
const KNOWN_FLOWER_DELAY: i32 = 600;
const TRAVEL_TICKS: i32 = 2400;
const MAX_BLACKLISTED_HIVES: usize = 3;
const HIVE_STUCK_TICKS: i32 = 60;
const TOO_FAR: f64 = 48.0;
const POLLINATE_RADIUS: i32 = 5;
const POLLINATE_MIN_TICKS: i32 = 400;
const POLLINATE_MAX_TICKS: i32 = 600;
const POLLINATE_STOP_COOLDOWN: i32 = 200;
const POLLINATE_RETRY_MIN: i32 = 20;
const POLLINATE_RETRY_MAX: i32 = 60;
const VALIDATE_COOLDOWN_MIN: i32 = 20;
const VALIDATE_COOLDOWN_MAX: i32 = 40;
const ANGER_SYNC_SLACK: i64 = 20;

fn bee_grudge(mob: &MobCore, player: &tuff_core::world::entity::NearbyPlayer) -> bool {
    mob.angry_at_player(player.uuid)
}

fn bee_food(item: tuff_vanilla_data::Item) -> bool {
    tuff_datapack::tags::is(tag::item::key::BEE_FOOD, item)
}

/// Whether a block attracts bees: tagged attractive, not waterlogged, and
/// only the upper half of a sunflower.
fn bee_attractive(state: tuff_vanilla_data::BlockState) -> bool {
    tuff_datapack::tags::is(tag::block::key::BEE_ATTRACTIVE, state.block())
        && state.get("waterlogged") != Some("true")
        && (state.block() != Block::Sunflower || state.get("half") == Some("upper"))
}

fn poison_hook(
    _mob: &MobCore,
    _target: &super::target::TargetView,
    hit: &mut tuff_core::world::entity::EntityHit,
    cx: &mut TickContext,
) {
    let seconds = match *cx.shared.difficulty.borrow() {
        Difficulty::Normal => 10,
        Difficulty::Hard => 18,
        _ => 0,
    };
    if seconds > 0 {
        hit.effects
            .push(ActiveEffect::timed(MobEffect::Poison, seconds * 20, 0));
    }
}

fn sting_hook(mob: &mut MobCore) {
    mob.signal = 1;
    mob.stop_being_angry();
}

fn nearest_flower(mob: &MobCore, cx: &TickContext) -> Option<BlockPos> {
    let origin = block_pos(mob.base.position);
    let mut best: Option<(f64, BlockPos)> = None;
    for dx in -POLLINATE_RADIUS..=POLLINATE_RADIUS {
        for dz in -POLLINATE_RADIUS..=POLLINATE_RADIUS {
            for dy in -POLLINATE_RADIUS..=POLLINATE_RADIUS {
                if dx.abs() + dy.abs() + dz.abs() > POLLINATE_RADIUS {
                    continue;
                }
                let pos = BlockPos::new(origin.x + dx, origin.y + dy, origin.z + dz);
                let Some(state) = (cx.block)(pos) else {
                    continue;
                };
                if !bee_attractive(state) {
                    continue;
                }
                let center = [pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5];
                let distance = mob.distance_sq(center);
                if best.is_none_or(|(d, _)| distance < d) {
                    best = Some((distance, pos));
                }
            }
        }
    }
    best.map(|(_, pos)| pos)
}

/// Flies to a flower within five blocks and hovers over it; more than 400
/// ticks of hovering (at most 600 in total) earn the nectar when the goal
/// stops.
#[derive(Debug, Default)]
struct Pollinate {
    target: Option<BlockPos>,
    successful: i32,
    ticks: i32,
    pollinating: bool,
    retry: i32,
    hover: Option<[f64; 3]>,
    last_sound_tick: i32,
}

impl Pollinate {
    fn new() -> Self {
        Self {
            retry: -1,
            ..Self::default()
        }
    }
}

impl Goal for Pollinate {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if self.retry < 0 {
            self.retry = cx.rng.gen_range(POLLINATE_RETRY_MIN..=POLLINATE_RETRY_MAX);
        }
        if self.retry > 0 {
            return false;
        }
        if mob.nectar || mob.anger.is_some() || cx.raining {
            return false;
        }
        if let Some(pos) = nearest_flower(mob, cx) {
            mob.flower = Some(pos);
            self.target = Some(pos);
            mob.move_to_position(
                [
                    f64::from(pos.x) + 0.5,
                    f64::from(pos.y) + 0.5,
                    f64::from(pos.z) + 0.5,
                ],
                1.2,
                cx,
            );
            true
        } else {
            self.retry = cx.rng.gen_range(POLLINATE_RETRY_MIN..=POLLINATE_RETRY_MAX);
            false
        }
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if !self.pollinating || mob.flower.is_none() || mob.anger.is_some() || cx.raining {
            return false;
        }
        if self.successful > POLLINATE_MIN_TICKS {
            cx.rng.gen_range(0.0..1.0f32) < 0.2
        } else {
            true
        }
    }

    fn start(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        self.successful = 0;
        self.ticks = 0;
        self.last_sound_tick = 0;
        self.hover = None;
        self.pollinating = true;
        mob.ticks_without_nectar = 0;
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        if self.successful > POLLINATE_MIN_TICKS {
            mob.nectar = true;
            mob.ticks_without_nectar = 0;
            mob.crops_grown = 0;
            mob.changed(data::SPECIES);
        }
        self.pollinating = false;
        self.target = None;
        self.hover = None;
        mob.navigation.stop();
        self.retry = POLLINATE_STOP_COOLDOWN;
    }

    fn every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(pos) = self.target else { return };
        self.ticks += 1;
        if self.ticks > POLLINATE_MAX_TICKS {
            mob.flower = None;
            self.pollinating = false;
            self.target = None;
            self.hover = None;
            self.retry = POLLINATE_STOP_COOLDOWN;
            return;
        }
        let base = [
            f64::from(pos.x) + 0.5,
            f64::from(pos.y) + 0.6,
            f64::from(pos.z) + 0.5,
        ];
        if mob.distance_sq(base) > 1.0 {
            self.hover = Some(base);
            mob.movement.set_wanted(base, 0.35);
            return;
        }
        let hover = *self.hover.get_or_insert(base);
        let on_hover = mob.distance_sq(hover) <= 0.1 * 0.1;
        let mut wanted = true;
        if on_hover {
            if cx.rng.gen_range(0..25) == 0 {
                let offset_x = (cx.rng.r#gen::<f32>() * 2.0 - 1.0) * 0.333_333_34;
                let offset_z = (cx.rng.r#gen::<f32>() * 2.0 - 1.0) * 0.333_333_34;
                self.hover = Some([
                    base[0] + f64::from(offset_x),
                    base[1],
                    base[2] + f64::from(offset_z),
                ]);
                mob.navigation.stop();
            } else {
                wanted = false;
            }
            mob.look.set_look_at(base, 10.0, mob.max_head_x_rot);
        }
        if wanted && let Some(hover) = self.hover {
            mob.movement.set_wanted(hover, 0.35);
        }
        self.successful += 1;
        if cx.rng.gen_range(0.0..1.0f32) < 0.05 && self.successful > self.last_sound_tick + 60 {
            self.last_sound_tick = self.successful;
            mob.sound(SoundEvent::EntityBeePollinate, 1.0, 1.0, cx);
        }
    }
}

/// Grows the crop under a bee that carries nectar and has a hive.
#[derive(Debug, Default)]
struct GrowCrop;

const CROPS_PER_POLLINATION: i32 = 10;

impl Goal for GrowCrop {
    fn flags(&self) -> Flags {
        Flags::NONE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        mob.crops_grown < CROPS_PER_POLLINATION
            && cx.rng.gen_range(0.0..1.0f32) >= 0.3
            && mob.anger.is_none()
            && mob.nectar
            && mob.hive.is_some_and(|h| {
                (cx.block)(h).is_some_and(hive_block)
                    && block_pos(mob.base.position).closer_than(h, TOO_FAR)
            })
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        self.can_use(mob, cx)
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        if cx.rng.gen_range(0..self.adjusted_delay(30)) != 0 {
            return;
        }
        let at = block_pos(mob.base.position);
        for depth in 1..=2 {
            let pos = BlockPos::new(at.x, at.y - depth, at.z);
            let Some(state) = (cx.block)(pos) else {
                continue;
            };
            if !tuff_datapack::tags::is(tag::block::key::BEE_GROWABLES, state.block()) {
                continue;
            }
            let grown = match state.block() {
                Block::CaveVines | Block::CaveVinesPlant => {
                    if state.berries() != Some(false) {
                        continue;
                    }
                    let Some(grown) = state.with_berries(true) else {
                        continue;
                    };
                    grown
                }
                _ => {
                    let Some(age) = state.get("age").and_then(|a| a.parse::<i32>().ok()) else {
                        continue;
                    };
                    if state
                        .property_values("age")
                        .and_then(|values| values.last())
                        .and_then(|max| max.parse::<i32>().ok())
                        .is_some_and(|max| age >= max)
                    {
                        continue;
                    }
                    let Some(grown) = state.with("age", &(age + 1).to_string()) else {
                        continue;
                    };
                    grown
                }
            };
            super::monster::level_event(pos, 2011, 15, cx);
            cx.effects.push(Effect::SetBlock { pos, state: grown });
            cx.effects.push(Effect::GameEvent {
                event: tuff_core::world::game_event::GameEvent::BlockChange,
                position: [
                    f64::from(pos.x) + 0.5,
                    f64::from(pos.y) + 0.5,
                    f64::from(pos.z) + 0.5,
                ],
                source: Some(mob.base.id),
            });
            mob.crops_grown += 1;
        }
    }
}

/// Validates the remembered hive every so often, dropping it if it is
/// gone, unloaded away from the bee, or out of range.
#[derive(Debug)]
struct ValidateHive {
    cooldown: i32,
    last_validate_tick: i64,
    drop_requested: bool,
}

impl ValidateHive {
    fn new() -> Self {
        Self {
            cooldown: 0,
            last_validate_tick: -1,
            drop_requested: false,
        }
    }
}

impl Goal for ValidateHive {
    fn flags(&self) -> Flags {
        Flags::NONE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if mob.anger.is_some() {
            return false;
        }
        if self.cooldown == 0 {
            self.cooldown = cx
                .rng
                .gen_range(VALIDATE_COOLDOWN_MIN..=VALIDATE_COOLDOWN_MAX);
        }
        cx.tick as i64 > self.last_validate_tick + i64::from(self.cooldown)
    }

    fn can_continue(&mut self, _mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        false
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        if let Some(hive) = mob.hive
            && let Some(state) = (cx.block)(hive)
            && (!hive_block(state) || !block_pos(mob.base.position).closer_than(hive, TOO_FAR))
        {
            mob.hive = None;
            self.drop_requested = true;
        }
        self.last_validate_tick = cx.tick as i64;
    }
}

/// Validates the remembered flower every so often, dropping it if it is no
/// longer a flower bees are attracted to.
#[derive(Debug)]
struct ValidateFlower {
    cooldown: i32,
    last_validate_tick: i64,
    drop_requested: bool,
}

impl ValidateFlower {
    fn new() -> Self {
        Self {
            cooldown: 0,
            last_validate_tick: -1,
            drop_requested: false,
        }
    }
}

impl Goal for ValidateFlower {
    fn flags(&self) -> Flags {
        Flags::NONE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if mob.anger.is_some() {
            return false;
        }
        if self.cooldown == 0 {
            self.cooldown = cx
                .rng
                .gen_range(VALIDATE_COOLDOWN_MIN..=VALIDATE_COOLDOWN_MAX);
        }
        cx.tick as i64 > self.last_validate_tick + i64::from(self.cooldown)
    }

    fn can_continue(&mut self, _mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        false
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        if let Some(flower) = mob.flower
            && let Some(state) = (cx.block)(flower)
            && !bee_attractive(state)
        {
            mob.flower = None;
            self.drop_requested = true;
        }
        self.last_validate_tick = cx.tick as i64;
    }
}

fn hive_block(state: tuff_vanilla_data::BlockState) -> bool {
    matches!(
        state.block(),
        tuff_vanilla_data::Block::Beehive | tuff_vanilla_data::Block::BeeNest
    )
}

fn hive_valid(mob: &MobCore, cx: &TickContext) -> bool {
    mob.hive.is_some_and(|hive| {
        (cx.block)(hive).is_some_and(hive_block)
            && block_pos(mob.base.position).closer_than(hive, TOO_FAR)
    })
}

fn wants_hive(mob: &MobCore, cx: &TickContext) -> bool {
    mob.cannot_enter_hive <= 0
        && mob.anger.is_none()
        && mob.target.is_none()
        && (mob.nectar
            || mob.ticks_without_nectar > NECTAR_TIMEOUT
            || tuff_core::world::bees_stay_in_hive(cx.shared, cx.shared.dimension(cx.dimension)))
        && !mob
            .hive
            .is_some_and(|hive| crate::hive::fire_near(cx.block, hive))
}

fn pathfind_randomly_towards(mob: &mut MobCore, cx: &mut TickContext, pos: BlockPos) {
    let target = [
        f64::from(pos.x) + 0.5,
        f64::from(pos.y),
        f64::from(pos.z) + 0.5,
    ];
    let here = block_pos(mob.base.position);
    let dy = pos.y - here.y;
    let y_offset = if dy > 2 {
        4
    } else if dy < -2 {
        -4
    } else {
        0
    };
    let mut horizontal = 6;
    let mut vertical = 8;
    let manhattan = here.dist_manhattan(pos);
    if manhattan < 15 {
        horizontal = manhattan / 2;
        vertical = manhattan / 2;
    }
    let Some(point) = super::random_pos::pos_towards_within(
        mob,
        horizontal,
        vertical,
        target,
        0.314_159_274_101_257_3,
        cx,
    ) else {
        return;
    };
    let point = [point[0], point[1] + f64::from(y_offset), point[2]];
    mob.move_to_position(point, 1.0, cx);
}

/// Enters a hive the bee is already hovering next to.
#[derive(Debug, Default)]
struct EnterHiveNear {
    has_stung: bool,
    pollinating: bool,
}

impl Goal for EnterHiveNear {
    fn flags(&self) -> Flags {
        Flags::NONE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if mob.anger.is_some() || self.has_stung || self.pollinating || !wants_hive(mob, cx) {
            return false;
        }
        mob.hive.is_some_and(|hive| {
            (cx.block)(hive).is_some_and(hive_block) && mob.distance_sq(hive.center()) < 4.0
        })
    }

    fn can_continue(&mut self, _mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        false
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        if let Some(hive) = mob.hive
            && (cx.block)(hive).is_some_and(hive_block)
        {
            cx.state
                .get::<crate::hive::Entries>()
                .push(mob.base.id, hive);
            mob.cannot_enter_hive = 20;
        }
    }
}

fn sync_hive_goals(core: &mut MobCore, has_stung: bool, pollinating: bool) {
    if let Some(goal) = core.goals.find_mut::<EnterHiveNear>() {
        goal.has_stung = has_stung;
        goal.pollinating = pollinating;
    }
    if let Some(goal) = core.goals.find_mut::<EnterHive>() {
        goal.has_stung = has_stung;
        goal.pollinating = pollinating;
    }
}

/// Heads for the hive the bee knows (or the nearest with room) when it
/// carries nectar or it is dark or wet.
#[derive(Debug, Default)]
struct EnterHive {
    retry: i32,
    blacklist: Vec<BlockPos>,
    travelling: i32,
    stuck: i32,
    has_stung: bool,
    pollinating: bool,
    last_path: Option<super::path::Path>,
}

impl EnterHive {
    fn drop_and_blacklist(&mut self, mob: &mut MobCore) {
        if let Some(hive) = mob.hive.take() {
            self.blacklist.push(hive);
            if self.blacklist.len() > MAX_BLACKLISTED_HIVES {
                self.blacklist.remove(0);
            }
        }
        self.retry = 200;
        self.travelling = 0;
        self.stuck = 0;
        self.last_path = None;
    }

    fn base_ready(&self, mob: &MobCore, cx: &TickContext) -> bool {
        mob.anger.is_none()
            && !self.has_stung
            && !self.pollinating
            && mob.home.is_none()
            && wants_hive(mob, cx)
    }

    fn reached_target(&self, mob: &MobCore, hive: BlockPos) -> bool {
        block_pos(mob.base.position).closer_than(hive, 2.0)
            || mob
                .navigation
                .path
                .as_ref()
                .is_some_and(|path| path.target == hive && path.reached && path.is_done())
    }

    fn target_valid(&self, mob: &MobCore, cx: &TickContext, hive: BlockPos) -> bool {
        (cx.block)(hive).is_some_and(hive_block)
            && block_pos(mob.base.position).closer_than(hive, TOO_FAR)
            && !self.reached_target(mob, hive)
    }

    fn locate_hive(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        let found: Vec<BlockPos> = cx
            .pois
            .closest_first(
                block_pos(mob.base.position),
                20,
                crate::world::poi::Occupancy::Any,
                |kind| kind == tuff_vanilla_data::registry::PointOfInterestType::Beehive,
            )
            .into_iter()
            .map(|(pos, _)| pos)
            .filter(|pos| (cx.block)(*pos).is_some_and(hive_block))
            .collect();
        if found.is_empty() {
            return false;
        }
        if let Some(pos) = found
            .iter()
            .copied()
            .find(|pos| !self.blacklist.contains(pos))
        {
            mob.hive = Some(pos);
            return true;
        }
        self.blacklist.clear();
        mob.hive = Some(found[0]);
        true
    }
}

impl Goal for EnterHive {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if !self.base_ready(mob, cx) {
            return false;
        }
        if mob.hive.is_none() {
            if self.retry > 0 {
                return false;
            }
            self.retry = 200;
            if !self.locate_hive(mob, cx) {
                return false;
            }
        }
        let Some(hive) = mob.hive else {
            return false;
        };
        self.target_valid(mob, cx, hive)
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if !self.base_ready(mob, cx) {
            return false;
        }
        let Some(hive) = mob.hive else {
            return false;
        };
        self.target_valid(mob, cx, hive)
    }

    fn start(&mut self, _mob: &mut MobCore, _cx: &mut TickContext) {
        self.travelling = 0;
        self.stuck = 0;
        self.last_path = None;
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        self.travelling = 0;
        self.stuck = 0;
        self.last_path = None;
        mob.navigation.stop();
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(hive) = mob.hive else { return };
        if !(cx.block)(hive).is_some_and(hive_block) {
            return;
        }
        self.travelling += 1;
        if self.travelling > self.adjusted_delay(TRAVEL_TICKS) {
            self.drop_and_blacklist(mob);
            return;
        }
        if !mob.navigation.is_done() {
            return;
        }
        let here = block_pos(mob.base.position);
        if here.closer_than(hive, 16.0) {
            let reach = if here.closer_than(hive, 3.0) { 1 } else { 2 };
            let _ = mob.move_to_entity_reach(
                [f64::from(hive.x), f64::from(hive.y), f64::from(hive.z)],
                reach,
                1.0,
                cx,
            );
            if !mob
                .navigation
                .path
                .as_ref()
                .is_some_and(|path| path.reached)
            {
                self.drop_and_blacklist(mob);
                return;
            }
            let same = self.last_path.as_ref().is_some_and(|last| {
                mob.navigation
                    .path
                    .as_ref()
                    .is_some_and(|path| path.same_nodes(last))
            });
            if same {
                self.stuck += 1;
                if self.stuck > HIVE_STUCK_TICKS {
                    mob.hive = None;
                    self.retry = 200;
                    self.stuck = 0;
                }
            } else {
                self.last_path = mob.navigation.path.clone();
            }
            return;
        }
        if !here.closer_than(hive, TOO_FAR) {
            mob.hive = None;
            self.retry = 200;
            return;
        }
        pathfind_randomly_towards(mob, cx, hive);
    }
}

/// Flies back toward the flower the bee remembers once it has gone long
/// enough without nectar.
#[derive(Debug, Default)]
struct GoToKnownFlower {
    travelling: i32,
    drop_requested: bool,
}

impl Goal for GoToKnownFlower {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        let Some(flower) = mob.flower else {
            return false;
        };
        if (cx.block)(flower).is_some_and(|s| !bee_attractive(s)) {
            mob.flower = None;
            return false;
        }
        mob.anger.is_none()
            && mob.home.is_none()
            && mob.ticks_without_nectar > KNOWN_FLOWER_DELAY
            && !block_pos(mob.base.position).closer_than(flower, 2.0)
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        self.can_use(mob, cx)
    }

    fn start(&mut self, _mob: &mut MobCore, _cx: &mut TickContext) {
        self.travelling = 0;
        self.drop_requested = false;
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        self.travelling = 0;
        mob.navigation.stop();
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(flower) = mob.flower else { return };
        self.travelling += 1;
        if self.travelling > self.adjusted_delay(TRAVEL_TICKS) {
            mob.flower = None;
            self.drop_requested = true;
            return;
        }
        if !mob.navigation.is_done() {
            return;
        }
        if !block_pos(mob.base.position).closer_than(flower, TOO_FAR) {
            mob.flower = None;
            self.drop_requested = true;
            return;
        }
        pathfind_randomly_towards(mob, cx, flower);
    }
}

/// Wanders through the air, preferring to head toward a distant hive or the
/// remembered flower.
#[derive(Debug, Default)]
struct BeeWander {
    target: [f64; 3],
}

impl BeeWander {
    fn find_pos(mob: &MobCore, cx: &mut TickContext) -> Option<[f64; 3]> {
        let here = block_pos(mob.base.position);
        let hive_valid = mob.hive.is_some_and(|hive| {
            (cx.block)(hive).is_some_and(hive_block) && here.closer_than(hive, TOO_FAR)
        });
        let threshold = if mob.hive.is_some() || mob.flower.is_some() {
            24.0
        } else {
            32.0
        };
        let view = if hive_valid
            && let Some(hive) = mob.hive
            && !here.closer_than(hive, threshold)
        {
            let center = hive.center();
            let from = mob.base.position;
            let delta = [
                center[0] - from[0],
                center[1] - from[1],
                center[2] - from[2],
            ];
            let length = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt();
            if length > 1.0e-5 {
                delta.map(|component| component / length)
            } else {
                super::ghast::view_vector(mob)
            }
        } else {
            super::ghast::view_vector(mob)
        };
        super::random_pos::flying_pos(mob, view, cx)
    }
}

impl Goal for BeeWander {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        mob.navigation.is_done() && cx.rng.gen_range(0..10) == 0
    }

    fn can_continue(&mut self, mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        !mob.navigation.is_done()
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        if let Some(target) = Self::find_pos(mob, cx) {
            self.target = target;
            mob.move_to_position(target, 1.0, cx);
        }
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        mob.navigation.stop();
    }
}

#[derive(Debug)]
pub struct Bee {
    has_stung: bool,
    time_since_sting: i32,
    anger_end: i64,
    flags: i8,
}

impl Bee {
    fn sync_anger(&mut self, core: &mut MobCore, now: u64) {
        let end = core.anger.map_or(-1, |a| now as i64 + i64::from(a.ticks));
        let stale =
            (end < 0) != (self.anger_end < 0) || (end - self.anger_end).abs() > ANGER_SYNC_SLACK;
        if stale {
            self.anger_end = end;
            core.changed(ANGER_TIME);
        }
    }
}

impl Species for Bee {
    fn debug_value(
        &self,
        core: &MobCore,
        feed: tuff_vanilla_data::registry::DebugSubscription,
        _tick: u64,
    ) -> Option<tuff_core::protocol::play::DebugValue> {
        (feed == tuff_vanilla_data::registry::DebugSubscription::Bees).then(|| {
            let travel_ticks = core
                .goals
                .find::<EnterHive>()
                .map_or(0, |goal| goal.travelling)
                .max(
                    core.goals
                        .find::<GoToKnownFlower>()
                        .map_or(0, |goal| goal.travelling),
                );
            let blacklisted_hives = core
                .goals
                .find::<EnterHive>()
                .map_or_else(Vec::new, |goal| goal.blacklist.clone());
            tuff_core::protocol::play::DebugValue::Bee {
                hive: core.hive,
                flower: core.flower,
                travel_ticks,
                blacklisted_hives,
            }
        })
    }

    fn create(_rng: &mut StdRng) -> Self {
        Self {
            has_stung: false,
            time_since_sting: 0,
            anger_end: -1,
            flags: 0,
        }
    }

    fn configure(core: &mut MobCore) {
        core.make_animal();
        core.omnidirectional_air = true;
        core.navigation.kind = NavKind::Fly;
        core.move_style = MoveStyle::Flying {
            hovers: true,
            max_turn: 20.0,
        };
        core.set_path_malus(tuff_vanilla_data::entity::PathType::Water, -1.0);
        core.set_path_malus(tuff_vanilla_data::entity::PathType::Fire, -1.0);
        core.attack_hook = Some(poison_hook);
        let mut goals = GoalSelector::default();
        goals.add(0, MeleeAttack::new(1.4, true).with_on_hit(sting_hook));
        goals.add(1, EnterHiveNear::default());
        goals.add(2, Breed::new(1.0));
        goals.add(3, Tempt::new(1.25, bee_food));
        goals.add(3, ValidateHive::new());
        goals.add(3, ValidateFlower::new());
        goals.add(4, Pollinate::new());
        goals.add(5, FollowParent::new(1.25));
        goals.add(5, EnterHive::default());
        goals.add(6, GoToKnownFlower::default());
        goals.add(7, GrowCrop);
        goals.add(8, BeeWander::default());
        goals.add(9, Float::new(core));
        goals.add(1, HurtByTarget::new(&[]).alerting(&[EntityType::Bee]));
        goals.add(
            2,
            NearestAttackablePlayer::with_interval(10, true, Some(bee_grudge)),
        );
        goals.add(3, ResetUniversalAnger::new(true));
        core.goals = goals;
    }

    fn load(&mut self, core: &mut MobCore, nbt: &mut Compound) {
        self.has_stung = take_bool(nbt, "HasStung").unwrap_or(false);
        core.nectar = take_bool(nbt, "HasNectar").unwrap_or(false);
        if core.nectar {
            core.ticks_without_nectar = 0;
        }
        core.flower = take(nbt, "flower_pos", |t| {
            let list = t.as_int_array()?;
            (list.len() == 3).then(|| BlockPos::new(list[0], list[1], list[2]))
        });
        core.hive = take(nbt, "hive_pos", |t| {
            let list = t.as_int_array()?;
            (list.len() == 3).then(|| BlockPos::new(list[0], list[1], list[2]))
        });
        core.cannot_enter_hive = take_number(nbt, "CannotEnterHiveTicks").map_or(0, |n| n as i32);
        if let Some(time) = take_number(nbt, "TicksSincePollination") {
            core.ticks_without_nectar = time as i32;
        }
        core.crops_grown = take_number(nbt, "CropsGrownSincePollination").map_or(0, |n| n as i32);
        self.anger_end = core.anger_loaded.map_or(-1, |(end, _)| end);
        let mut flags = 0i8;
        if self.has_stung {
            flags |= FLAG_STUNG;
        }
        if core.nectar {
            flags |= FLAG_NECTAR;
        }
        self.flags = flags;
        sync_hive_goals(core, self.has_stung, false);
    }

    fn save(&self, core: &MobCore, out: &mut Compound) {
        out.insert("HasStung", self.has_stung);
        out.insert("HasNectar", core.nectar);
        out.insert("TicksSincePollination", core.ticks_without_nectar);
        out.insert("CannotEnterHiveTicks", core.cannot_enter_hive);
        out.insert("CropsGrownSincePollination", core.crops_grown);
        if let Some(pos) = core.hive {
            out.insert("hive_pos", Tag::IntArray(vec![pos.x, pos.y, pos.z]));
        }
        if let Some(pos) = core.flower {
            out.insert("flower_pos", Tag::IntArray(vec![pos.x, pos.y, pos.z]));
        }
    }

    fn metadata(&self, _core: &MobCore) -> Vec<(u8, MetadataValue)> {
        vec![
            (data::SPECIES, MetadataValue::Byte(self.flags)),
            (ANGER_TIME, MetadataValue::VarLong(self.anger_end)),
        ]
    }

    fn sounds(&self, _core: &MobCore) -> MobSounds {
        MobSounds {
            ambient: Some(SoundEvent::EntityBeeLoopAggressive),
            hurt: Some(SoundEvent::EntityBeeHurt),
            death: Some(SoundEvent::EntityBeeDeath),
            step: None,
            volume: 1.0,
        }
    }

    fn is_food<M: tuff_item::item::Mode>(&self, stack: &ItemStack<M>) -> bool {
        bee_food(stack.item())
    }

    fn ai_step(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        core.update_anger(false, cx);
        core.cannot_enter_hive = (core.cannot_enter_hive - 1).max(0);
        if core.signal != 0 {
            core.signal = 0;
            if !self.has_stung {
                self.has_stung = true;
                self.time_since_sting = 0;
                core.sound(SoundEvent::EntityBeeSting, 1.0, 1.0, cx);
            }
        }
        if self.has_stung {
            self.time_since_sting += 1;
            let bound = (STING_DEATH_TICKS - self.time_since_sting).clamp(1, STING_DEATH_TICKS);
            if self.time_since_sting % 5 == 0 && cx.rng.gen_range(0..bound) == 0 {
                core.hurt_later(f32::MAX, &damage_type::GENERIC);
            }
        }
        if !core.nectar {
            core.ticks_without_nectar += 1;
        }
        if core.body.in_water {
            core.underwater_ticks += 1;
        } else {
            core.underwater_ticks = 0;
        }
        if core.underwater_ticks > DROWN_TICKS {
            core.hurt_later(1.0, &damage_type::DROWN);
        }
        let rolling = core.anger.is_some()
            && !self.has_stung
            && core
                .target_view(cx)
                .is_some_and(|target| core.distance_sq(target.position) < 4.0);
        let mut flags = 0i8;
        if rolling {
            flags |= FLAG_ROLLING;
        }
        if self.has_stung {
            flags |= FLAG_STUNG;
        }
        if core.nectar {
            flags |= FLAG_NECTAR;
        }
        if flags != self.flags {
            self.flags = flags;
            core.changed(data::SPECIES);
        }
        if core.tick_count > 0 && core.tick_count.is_multiple_of(20) && !hive_valid(core, cx) {
            core.hive = None;
        }
        self.sync_anger(core, cx.tick);
        if let Some(goal) = core.goals.find_mut::<Pollinate>()
            && goal.retry > 0
        {
            goal.retry -= 1;
        }
        if let Some(goal) = core.goals.find_mut::<EnterHive>()
            && goal.retry > 0
        {
            goal.retry -= 1;
        }
        let pollinating = core
            .goals
            .find::<Pollinate>()
            .is_some_and(|goal| goal.pollinating);
        sync_hive_goals(core, self.has_stung, pollinating);
        let hive_dropped = core
            .goals
            .find_mut::<ValidateHive>()
            .is_some_and(|goal| std::mem::take(&mut goal.drop_requested));
        if hive_dropped && let Some(goal) = core.goals.find_mut::<EnterHive>() {
            goal.retry = 200;
        }
        let flower_dropped = core
            .goals
            .find_mut::<ValidateFlower>()
            .is_some_and(|goal| std::mem::take(&mut goal.drop_requested));
        let flower_dropped = flower_dropped
            || core
                .goals
                .find_mut::<GoToKnownFlower>()
                .is_some_and(|goal| std::mem::take(&mut goal.drop_requested));
        if flower_dropped && let Some(goal) = core.goals.find_mut::<Pollinate>() {
            goal.retry = cx.rng.gen_range(POLLINATE_RETRY_MIN..=POLLINATE_RETRY_MAX);
        }
    }

    fn after_hurt(&mut self, core: &mut MobCore, _damage: &super::Damage, _cx: &mut TickContext) {
        if let Some(goal) = core.goals.find_mut::<Pollinate>() {
            goal.pollinating = false;
        }
    }

    fn offspring(&self, _partner: &Self, _rng: &mut StdRng) -> Self {
        Self {
            has_stung: false,
            time_since_sting: 0,
            anger_end: -1,
            flags: 0,
        }
    }

    fn experience(&self, _core: &MobCore, rng: &mut StdRng) -> i32 {
        1 + rng.gen_range(0..3)
    }

    fn remove_when_far_away(&self, _core: &MobCore) -> bool {
        false
    }
}

/// Registers the bee's loader.
pub fn register(registry: &mut tuff_core::world::entity::Registry) {
    registry.register(EntityType::Bee, super::load::<Bee>);
    registry.register_spawn_rule(EntityType::Bee, super::spawning::animal_rule);
}

#[cfg(test)]
mod tests {
    use rand::SeedableRng;
    use rand::rngs::StdRng;
    use tuff_vanilla_data::Block;

    use super::*;
    use tuff_core::world::entity::EntityBase;

    /// A bee over a stone floor with one dandelion at `flower`.
    fn with_bee(flower: BlockPos, f: impl FnOnce(&mut MobCore, &mut Bee, &mut TickContext)) {
        let shared = tuff_test_support::bare_shared();
        let block = move |pos: BlockPos| {
            Some(if pos == flower {
                Block::Dandelion.default_state()
            } else if pos.y < 64 {
                Block::Stone.default_state()
            } else {
                Block::Air.default_state()
            })
        };
        let light = |_: BlockPos| Some((15, 0));
        let biome = |_: BlockPos| Some("minecraft:plains");
        let mut rng = StdRng::seed_from_u64(1);
        let mut effects_out = Vec::new();
        let mut budget = 10_000;
        let pois = crate::world::poi::PoiStore::default();
        let mut cx = TickContext {
            tick: 1,
            dimension: tuff_core::world::dimension::DimensionId::for_tests(0),
            block: &block,
            light: &light,
            sky_darken: 0,
            ambient_light: 0.0,
            monsters_burn: true,
            raining: false,
            biome: &biome,
            container: &|_| None,
            container_info: &|_| Default::default(),
            inhabited_time: &|_| 0,
            min_y: -64,
            max_y: 319,
            players: &[],
            players_in_dimension: 0,
            entities: &[],
            entity_grid: None,
            pistons: &[],
            parts: &[],
            shared: &shared,
            rng: &mut rng,
            effects: &mut effects_out,
            path_budget: &mut budget,
            pois: &pois,
            state: &tuff_core::world::region_api::RegionStateLock::default(),
        };
        // Spawn already hovering over the flower: this is a species-level
        // unit test, so nothing actually applies `movement.set_wanted` to
        // `base.position` the way a real region tick would.
        let position = [
            flower.x as f64 + 0.5,
            flower.y as f64 + 0.6,
            flower.z as f64 + 0.5,
        ];
        let base = EntityBase::new(EntityType::Bee, 1, 1, position, [0.0; 3]);
        let mut core = MobCore::new(base);
        Bee::configure(&mut core);
        let mut bee = Bee::create(cx.rng);
        f(&mut core, &mut bee, &mut cx);
    }

    #[tuff_core::watchdog]
    #[test]
    fn bee_data_indices_match_the_dumped_layout() {
        let layout = EntityType::Bee.data_layout();
        assert_eq!(layout.len(), ANGER_TIME as usize + 1);
        assert_eq!(
            layout[data::SPECIES as usize],
            MetadataValue::Byte(0).type_id() as u8
        );
        assert_eq!(
            layout[ANGER_TIME as usize],
            MetadataValue::VarLong(0).type_id() as u8
        );
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_bee_pollinates_a_nearby_flower_and_eventually_loses_the_nectar() {
        let flower = BlockPos::new(2, 65, 0);
        with_bee(flower, |core, bee, cx| {
            let mut pollinate = Pollinate::default();
            assert!(
                pollinate.can_use(core, cx) || {
                    pollinate.retry = 0;
                    pollinate.can_use(core, cx)
                }
            );
            pollinate.start(core, cx);
            for _ in 0..500 {
                pollinate.tick(core, cx);
                bee.ai_step(core, cx);
                if pollinate.successful > POLLINATE_MIN_TICKS {
                    break;
                }
            }
            assert!(!core.nectar, "nectar only arrives when the goal stops");
            pollinate.stop(core, cx);
            assert!(core.nectar, "the bee should have picked up nectar");
            assert_eq!(core.flower, Some(flower));

            core.nectar = false;
            assert!(!wants_hive(core, cx));
            for _ in 0..(NECTAR_TIMEOUT + 1) {
                bee.ai_step(core, cx);
            }
            assert!(
                wants_hive(core, cx),
                "a bee tired of looking for nectar heads home"
            );
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_bee_under_water_drowns_after_twenty_ticks() {
        with_bee(BlockPos::new(2, 65, 0), |core, bee, cx| {
            core.body.in_water = true;
            for _ in 0..DROWN_TICKS {
                bee.ai_step(core, cx);
            }
            assert!(core.pending_hurts.is_empty());
            bee.ai_step(core, cx);
            assert_eq!(core.pending_hurts.len(), 1);
            core.body.in_water = false;
            bee.ai_step(core, cx);
            assert_eq!(core.underwater_ticks, 0);
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn the_hive_blacklist_keeps_three_and_a_known_flower_waits_six_hundred_ticks() {
        with_bee(BlockPos::new(2, 65, 0), |core, _bee, cx| {
            let mut goal = EnterHive::default();
            for x in 0..5 {
                core.hive = Some(BlockPos::new(x, 70, 0));
                goal.drop_and_blacklist(core);
            }
            assert_eq!(goal.blacklist.len(), MAX_BLACKLISTED_HIVES);
            assert_eq!(goal.blacklist[0], BlockPos::new(2, 70, 0));
            assert!(core.hive.is_none());

            let mut known = GoToKnownFlower::default();
            core.flower = Some(BlockPos::new(2, 65, 0));
            core.base.position = [30.5, 65.0, 0.5];
            core.ticks_without_nectar = KNOWN_FLOWER_DELAY;
            assert!(!known.can_use(core, cx));
            core.ticks_without_nectar += 1;
            assert!(known.can_use(core, cx));
            core.flower = Some(BlockPos::new(30, 65, 0));
            assert!(!known.can_use(core, cx), "not a flower anymore");
            assert!(core.flower.is_none());
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_bee_hovers_but_air_travel_pulls_down_once_gravity_is_on() {
        with_bee(BlockPos::new(100, 65, 0), |core, _, cx| {
            core.base.position = [0.5, 70.0, 0.5];
            core.base.no_gravity = true;
            core.travel([0.0; 3], cx);
            assert!(core.base.velocity[1].abs() < 1e-9);
            core.base.no_gravity = false;
            core.travel([0.0; 3], cx);
            assert!(core.base.velocity[1] < 0.0);
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_bee_and_a_parrot_navigate_by_flight() {
        with_bee(BlockPos::new(100, 65, 0), |core, _, cx| {
            assert_eq!(core.navigation.kind, NavKind::Fly);
            assert!(!core.flying && core.omnidirectional_air);
            assert!(matches!(core.move_style, MoveStyle::Flying { .. }));
            let target = BlockPos::new(core.base.position[0].floor() as i32 + 4, 70, 0);
            let path = core
                .create_path(target, 0, false, cx)
                .expect("a flight path");
            assert_eq!(path.end().map(|n| n.pos()), Some(target));
        });
        let mut parrot = MobCore::new(EntityBase::new(
            EntityType::Parrot,
            2,
            2,
            [0.0; 3],
            [0.0; 3],
        ));
        super::super::parrot::Parrot::configure(&mut parrot);
        assert_eq!(parrot.navigation.kind, NavKind::Fly);
        assert!(matches!(parrot.move_style, MoveStyle::Flying { .. }));
        assert!(!parrot.flying && parrot.omnidirectional_air);
    }

    #[tuff_core::watchdog]
    #[test]
    fn stinging_marks_it_and_it_dies_a_while_later() {
        with_bee(BlockPos::new(100, 65, 0), |core, bee, cx| {
            sting_hook(core);
            bee.ai_step(core, cx);
            assert!(bee.has_stung);
            assert_eq!(bee.time_since_sting, 1);

            for _ in 0..STING_DEATH_TICKS {
                bee.ai_step(core, cx);
            }
            assert!(
                core.pending_hurts.iter().any(|(a, _)| *a == f32::MAX),
                "a stung bee eventually takes lethal damage"
            );
        });
    }
}
