//! Polar bears: neutral land animals that never breed by feeding (babies
//! only come from a natural spawn group, verified against the vanilla
//! reference), fight back once hurt, and protect nearby cubs by attacking
//! any player while one is close.

use rand::Rng;
use rand::rngs::StdRng;
use tuff_core::world::entity::{
    Effect, NearbyPlayer, NeighbourTask, Notice, RegionEntity, TickContext,
};
use tuff_vanilla_data::registry::{EntityType, SoundEvent};

use super::goal::{Flags, Goal, GoalSelector};
use super::goals::{FollowParent, LookAtPlayer, Panic, RandomLookAround, RandomStroll};
use super::physics;
use super::target::{
    NearestAttackableEntity, NearestAttackablePlayer, ResetUniversalAnger, TargetView,
};
use super::{MobCore, MobSounds, Species, data};
use tuff_core::protocol::play::MetadataValue;
use tuff_world_model::BlockPos;

const STANDING: u8 = data::SPECIES;
const CUB_RANGE: [f64; 3] = [8.0, 4.0, 8.0];
const ANGER_FOLLOW_INTERVAL: i32 = 10;
const PROTECTIVE_INTERVAL: i32 = 20;
const ATTACK_INTERVAL: i32 = 20;
const CAN_USE_COOLDOWN: u64 = 20;
const WARNING_TICKS: i32 = 40;
const ALERT_RANGE_Y: f64 = 10.0;

fn animal_experience(rng: &mut StdRng) -> i32 {
    1 + rng.gen_range(0..3)
}

fn is_adult(core: &MobCore, _cx: &TickContext) -> bool {
    !core.is_baby()
}

/// Whether an adult of its kind with a nearby cub should be on alert:
/// mirrors vanilla's protective-mother trigger (any non-baby polar bear
/// within an 8x4x8 box around it that is itself a cub).
fn has_nearby_cub(mob: &MobCore, cx: &TickContext) -> bool {
    if mob.is_baby() {
        return false;
    }
    let area = physics::inflate(mob.bounds(), CUB_RANGE);
    cx.entities.iter().any(|e| {
        e.kind == EntityType::PolarBear
            && e.living.is_some_and(|l| l.alive && l.age < 0)
            && physics::intersects(e.bounds, area)
    })
}

fn grudge(mob: &MobCore, player: &NearbyPlayer) -> bool {
    mob.angry_at_player(player.uuid)
}

/// A polar bear's melee attack: also raises itself and warns shortly
/// before each blow, whenever the target is close.
#[derive(Debug)]
struct PolarBearAttack {
    speed: f64,
    path_target: Option<[f64; 3]>,
    until_repath: i32,
    until_attack: i32,
    last_can_use: Option<u64>,
    path: Option<super::path::Path>,
}

impl PolarBearAttack {
    fn new(speed: f64) -> Self {
        Self {
            speed,
            path_target: None,
            until_repath: 0,
            until_attack: 0,
            last_can_use: None,
            path: None,
        }
    }

    fn chase(&mut self, mob: &mut MobCore, target: &TargetView, cx: &mut TickContext) {
        self.until_repath = (self.until_repath - 1).max(0);
        let stale = self.path_target.is_none_or(|last| {
            tuff_core::world::distance_sq(target.position, last) >= 1.0
                || cx.rng.r#gen::<f32>() < 0.05
        });
        if !(self.until_repath <= 0 && stale) {
            return;
        }
        self.path_target = Some(target.position);
        let gap_sq = mob.distance_sq(target.position);
        let range_penalty = if gap_sq > 1024.0 {
            10
        } else if gap_sq > 256.0 {
            5
        } else {
            0
        };
        let mut wait = 4 + cx.rng.gen_range(0..7) + range_penalty;
        if !mob.move_to_entity_reach(target.position, 0, self.speed, cx) {
            wait += 15;
        }
        self.until_repath = self.adjusted_delay(wait);
    }
}

impl Goal for PolarBearAttack {
    fn flags(&self) -> Flags {
        Flags::MOVE | Flags::LOOK
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if self
            .last_can_use
            .is_some_and(|last| cx.tick.saturating_sub(last) < CAN_USE_COOLDOWN)
        {
            return false;
        }
        self.last_can_use = Some(cx.tick);
        let Some(target) = mob.target_view(cx).filter(|t| t.alive) else {
            return false;
        };
        let path = mob.create_path(physics::block_pos(target.position), 0, true, cx);
        let found = path.is_some();
        self.path = path;
        found || mob.within_melee_range(&target)
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        let Some(target) = mob.target_view(cx).filter(|t| t.alive) else {
            return false;
        };
        if !mob.within_home(physics::block_pos(target.position)) {
            return false;
        }
        !(target.is_player() && target.creative)
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let path = self.path.take();
        mob.move_along(path, self.speed, cx);
        mob.set_aggressive(false);
        self.until_repath = 0;
        self.until_attack = 0;
    }

    fn stop(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        if mob
            .target_view(cx)
            .is_none_or(|t| t.is_player() && t.creative)
        {
            mob.target = None;
        }
        mob.set_aggressive(false);
        mob.navigation.stop();
    }

    fn every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(target) = mob.target_view(cx) else {
            return;
        };
        mob.look.set_look_at(target.eye, 30.0, 30.0);
        self.chase(mob, &target, cx);
        self.until_attack = (self.until_attack - 1).max(0);
        let width = target.bounds[3] - target.bounds[0];
        let distance = mob.distance_sq(target.position);
        let can_attack = self.until_attack <= 0
            && mob.within_melee_range(&target)
            && mob.has_line_of_sight(&target, cx);
        if can_attack {
            self.until_attack = self.adjusted_delay(ATTACK_INTERVAL);
            mob.hurt_target(&target, cx);
            mob.set_aggressive(false);
        } else if distance < (width + 3.0) * (width + 3.0) {
            if self.until_attack <= 0 {
                mob.set_aggressive(false);
                self.until_attack = self.adjusted_delay(ATTACK_INTERVAL);
            }
            if self.until_attack <= 10 {
                mob.set_aggressive(true);
                mob.signal = 1;
            }
        } else {
            self.until_attack = self.adjusted_delay(ATTACK_INTERVAL);
            mob.set_aggressive(false);
        }
    }
}

/// The baby's and adult's panic damage tags differ: babies panic at every
/// panic cause, adults only at environmental ones.
#[derive(Debug)]
struct PolarBearPanic {
    adult: Panic,
    baby: Panic,
    active_baby: bool,
}

impl PolarBearPanic {
    fn new() -> Self {
        Self {
            adult: Panic::new(2.0).caused_by("minecraft:panic_environmental_causes"),
            baby: Panic::new(2.0).caused_by("minecraft:panic_causes"),
            active_baby: false,
        }
    }
}

impl Goal for PolarBearPanic {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        let baby = mob.is_baby();
        let can = if baby {
            self.baby.can_use(mob, cx)
        } else {
            self.adult.can_use(mob, cx)
        };
        if can {
            self.active_baby = baby;
        }
        can
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if self.active_baby {
            self.baby.can_continue(mob, cx)
        } else {
            self.adult.can_continue(mob, cx)
        }
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        if self.active_baby {
            self.baby.start(mob, cx);
        } else {
            self.adult.start(mob, cx);
        }
    }

    fn stop(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        if self.active_baby {
            self.baby.stop(mob, cx);
        } else {
            self.adult.stop(mob, cx);
        }
    }
}

/// A hurt cub calls nearby adults for help instead of fighting itself.
#[derive(Debug, Default)]
struct PolarBearCubHurtBy {
    timestamp: Option<u64>,
}

impl Goal for PolarBearCubHurtBy {
    fn flags(&self) -> Flags {
        Flags::TARGET
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if !mob.is_baby() {
            return false;
        }
        let Some((attacker, at)) = mob.last_hurt_by_mob else {
            return false;
        };
        if self.timestamp == Some(at) {
            return false;
        }
        let Some(target) = super::target::view(cx, attacker) else {
            return false;
        };
        if target.is_player() && cx.shared.game_rules.borrow().bool("universal_anger") {
            return false;
        }
        mob.can_attack(&target, cx) && mob.within_home(super::physics::block_pos(target.position))
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some((attacker, at)) = mob.last_hurt_by_mob else {
            return;
        };
        self.timestamp = Some(at);
        let range = mob.follow_range();
        let [x, y, z] = mob.base.position;
        let (bx, by, bz) = (x.floor(), y.floor(), z.floor());
        let area = [
            bx - range,
            by - ALERT_RANGE_Y,
            bz - range,
            bx + 1.0 + range,
            by + 1.0 + ALERT_RANGE_Y,
            bz + 1.0 + range,
        ];
        cx.effects.push(Effect::InNeighbours {
            area,
            run: NeighbourTask(std::sync::Arc::new(move |world| {
                let ids = world.entity_ids_of(&[EntityType::PolarBear]);
                for id in ids {
                    let helps = world.entity(id).is_some_and(|tracked| {
                        tracked.entity.living().is_some_and(|living| {
                            living.alive && living.target.is_none() && living.age >= 0
                        }) && tuff_core::world::physics::intersects(tracked.entity.bounds(), area)
                    });
                    if helps && let Some(tracked) = world.entity_mut(id) {
                        tracked.entity.notice(Notice::Alert { attacker });
                    }
                }
            })),
        });
        for other in cx.entities {
            let helps = other.id != mob.base.id
                && other.kind == EntityType::PolarBear
                && other
                    .living
                    .is_some_and(|l| l.alive && l.target.is_none() && l.age >= 0)
                && physics::intersects(other.bounds, area);
            if helps {
                cx.effects.push(Effect::Notify {
                    target: other.id,
                    notice: Notice::Alert { attacker },
                });
            }
        }
    }

    fn can_continue(&mut self, _mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        false
    }
}

#[derive(Debug, Default)]
pub struct PolarBear {
    standing: bool,
    warning_ticks: i32,
}

impl Species for PolarBear {
    fn create(_rng: &mut StdRng) -> Self {
        Self::default()
    }

    fn remove_when_far_away(&self, _core: &MobCore) -> bool {
        false
    }

    fn configure(core: &mut MobCore) {
        core.make_animal();
        let mut goals = GoalSelector::default();
        goals.add(0, super::goals::Float::new(core));
        goals.add(1, PolarBearAttack::new(1.25));
        goals.add(1, PolarBearPanic::new());
        goals.add(4, FollowParent::new(1.25));
        goals.add(5, RandomStroll::with_interval(1.0, RandomStroll::INTERVAL));
        goals.add(6, LookAtPlayer::new(6.0));
        goals.add(7, RandomLookAround::default());
        goals.add(
            1,
            super::target::HurtByTarget::new(&[]).when(|mob, _| !mob.is_baby()),
        );
        goals.add(1, PolarBearCubHurtBy::default());
        goals.add(5, ResetUniversalAnger::new(false));
        goals.add(
            2,
            NearestAttackablePlayer::with_interval(PROTECTIVE_INTERVAL, true, None)
                .when(has_nearby_cub),
        );
        goals.add(
            3,
            NearestAttackablePlayer::with_interval(ANGER_FOLLOW_INTERVAL, true, Some(grudge)),
        );
        goals.add(
            4,
            NearestAttackableEntity::new(&[EntityType::Fox], true).when(is_adult),
        );
        core.goals = goals;
    }

    fn metadata(&self, _core: &MobCore) -> Vec<(u8, MetadataValue)> {
        vec![(STANDING, MetadataValue::Boolean(self.standing))]
    }

    fn sounds(&self, core: &MobCore) -> MobSounds {
        MobSounds {
            ambient: Some(if core.is_baby() {
                SoundEvent::EntityPolarBearAmbientBaby
            } else {
                SoundEvent::EntityPolarBearAmbient
            }),
            hurt: Some(SoundEvent::EntityPolarBearHurt),
            death: Some(SoundEvent::EntityPolarBearDeath),
            step: Some(SoundEvent::EntityPolarBearStep),
            volume: 1.0,
        }
    }

    fn tick(&mut self, _core: &mut MobCore, _cx: &mut TickContext) {
        if self.warning_ticks > 0 {
            self.warning_ticks -= 1;
        }
    }

    fn ai_step(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        core.update_anger(true, cx);
        let standing = core.aggressive;
        if standing != self.standing {
            self.standing = standing;
            core.changed(STANDING);
        }
        if core.signal != 0 {
            core.signal = 0;
            if self.warning_ticks <= 0 {
                core.sound(SoundEvent::EntityPolarBearWarning, 1.0, 1.0, cx);
                self.warning_ticks = WARNING_TICKS;
            }
        }
    }

    fn experience(&self, _core: &MobCore, rng: &mut StdRng) -> i32 {
        animal_experience(rng)
    }
}

fn spawn_rule(
    kind: EntityType,
    level: &super::spawning::SpawnLevel,
    pos: BlockPos,
    reason: super::spawning::SpawnReason,
    rng: &mut StdRng,
) -> bool {
    let alternate = (level.biome)(pos).is_some_and(|biome| {
        tuff_datapack::tags::has(
            tuff_vanilla_data::tag::worldgen::biome::key::POLAR_BEARS_SPAWN_ON_ALTERNATE_BLOCKS,
            biome,
        )
    });
    if alternate {
        return level.raw_brightness(pos, 0) > 8
            && (level.block)(BlockPos::new(pos.x, pos.y - 1, pos.z)).is_some_and(|state| {
                tuff_datapack::tags::is(
                    tuff_vanilla_data::tag::block::key::POLAR_BEARS_SPAWNABLE_ON_ALTERNATE,
                    state.block(),
                )
            });
    }
    super::spawning::animal_rule(kind, level, pos, reason, rng)
}

pub fn register(registry: &mut tuff_core::world::entity::Registry) {
    registry.register(EntityType::PolarBear, super::load::<PolarBear>);
    registry.register_spawn_rule(EntityType::PolarBear, spawn_rule);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuff_core::world::entity::{EntityBase, EntitySummary, LivingSummary, NearbyPlayer};

    /// A tick context like `super::super::tests::with_context`'s, but with
    /// caller-chosen nearby entities: that helper's fields are borrowed for
    /// its own call scope, so a test cannot reassign `cx.entities`
    /// afterwards to something scoped to its own closure body.
    fn with_entities_context(
        entities: &[EntitySummary],
        f: impl FnOnce(&mut MobCore, &mut TickContext),
    ) {
        let shared = tuff_test_support::bare_shared();
        let block = |pos: BlockPos| {
            Some(if pos.y < 64 {
                tuff_vanilla_data::Block::GrassBlock.default_state()
            } else {
                tuff_vanilla_data::Block::Air.default_state()
            })
        };
        let light = |_: BlockPos| Some((15, 0));
        let biome = |_: BlockPos| Some("minecraft:plains");
        let mut rng = <rand::rngs::StdRng as rand::SeedableRng>::seed_from_u64(1);
        let mut effects = Vec::new();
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
            entities,
            entity_grid: None,
            pistons: &[],
            parts: &[],
            shared: &shared,
            rng: &mut rng,
            effects: &mut effects,
            path_budget: &mut budget,
            pois: &pois,
            state: &tuff_core::world::region_api::RegionStateLock::default(),
        };
        let base = EntityBase::new(EntityType::PolarBear, 1, 1, [0.5, 64.0, 0.5], [0.0; 3]);
        let mut core = MobCore::new(base);
        f(&mut core, &mut cx);
    }

    #[tuff_core::watchdog]
    #[test]
    fn polar_bear_data_index_matches_the_dumped_layout() {
        let layout = EntityType::PolarBear.data_layout();
        assert_eq!(layout.len(), STANDING as usize + 1);
        assert_eq!(
            layout[STANDING as usize],
            MetadataValue::Boolean(false).type_id() as u8
        );
    }

    fn cub(id: i32, position: [f64; 3]) -> EntitySummary {
        EntitySummary {
            id,
            uuid: 2,
            kind: EntityType::PolarBear,
            position,
            velocity: [0.0; 3],
            yaw: 0.0,
            bounds: [
                position[0] - 0.3,
                position[1],
                position[2] - 0.3,
                position[0] + 0.3,
                position[1] + 0.7,
                position[2] + 0.3,
            ],
            living: Some(LivingSummary {
                unpushable: false,
                alive: true,
                target: None,
                age: -100,
                in_love: false,
                panicking: false,
                eye_height: 0.5,
                in_water: false,
                seen_as_enemy: true,
                enemy: false,
                health: 20.0,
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
    fn a_bear_with_a_nearby_cub_turns_protective() {
        let cubs = [cub(9, [1.5, 64.0, 0.5])];
        with_entities_context(&cubs, |core, cx| {
            PolarBear::configure(core);
            assert!(has_nearby_cub(core, cx));
        });
        with_entities_context(&[], |core, cx| {
            PolarBear::configure(core);
            assert!(!has_nearby_cub(core, cx));
        });
    }

    fn fox(id: i32, position: [f64; 3]) -> EntitySummary {
        EntitySummary {
            kind: EntityType::Fox,
            ..cub(id, position)
        }
    }

    fn picks_fox(baby: bool) -> bool {
        let foxes = [fox(9, [3.5, 64.0, 0.5])];
        let mut picked = false;
        with_entities_context(&foxes, |core, cx| {
            PolarBear::configure(core);
            core.set_baby(baby);
            let mut goal = NearestAttackableEntity::new(&[EntityType::Fox], true).when(is_adult);
            picked = (0..400).any(|_| {
                use crate::goal::Goal;
                goal.can_use(core, cx)
            });
        });
        picked
    }

    #[tuff_core::watchdog]
    #[test]
    fn adult_bears_hunt_foxes_and_cubs_do_not() {
        assert!(picks_fox(false));
        assert!(!picks_fox(true));
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_cub_itself_is_never_protective() {
        let cubs = [cub(9, [0.5, 64.0, 0.5])];
        with_entities_context(&cubs, |core, cx| {
            PolarBear::configure(core);
            core.set_baby(true);
            assert!(!has_nearby_cub(core, cx));
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn grudge_only_targets_the_bear_is_angry_at() {
        let mut core = {
            let base = tuff_core::world::entity::EntityBase::new(
                EntityType::PolarBear,
                1,
                1,
                [0.0; 3],
                [0.0; 3],
            );
            MobCore::new(base)
        };
        let angry_at = NearbyPlayer {
            id: 1,
            uuid: 42,
            name: "",
            position: [0.0; 3],
            eye_height: 1.62,
            yaw: 0.0,
            pitch: 0.0,
            held: [None, None],
            creative: false,
            height: 1.8,
            sneaking: false,
            invisible: false,
            invulnerable: false,
            armor: [None, None, None, None],
            effects: 0,
            movement: [0.0; 3],
            vehicle: None,
            sleeping: None,
            last_hurt_by: None,
            last_hurt_mob: None,
            perchable: false,
            sprinting: false,
            knockback_resistance: 0.0,
        };
        let stranger = NearbyPlayer {
            uuid: 7,
            ..angry_at
        };
        assert!(!grudge(&core, &angry_at));
        core.anger = Some(crate::target::Anger {
            target: 42,
            ticks: 400,
            universal: false,
        });
        assert!(grudge(&core, &angry_at));
        assert!(!grudge(&core, &stranger));
    }

    #[tuff_core::watchdog]
    #[test]
    fn standing_follows_the_melee_attack_flag() {
        super::super::tests::with_context(|core, cx| {
            PolarBear::configure(core);
            let mut bear = PolarBear::default();
            assert!(!bear.standing);
            core.set_aggressive(true);
            bear.ai_step(core, cx);
            assert!(bear.standing);
            core.set_aggressive(false);
            bear.ai_step(core, cx);
            assert!(!bear.standing);
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn spawns_follow_animal_rules_outside_alternate_biomes() {
        use rand::SeedableRng;
        let mut rng = StdRng::seed_from_u64(1);
        let overworld =
            tuff_vanilla_data::dimension_type::DimensionType::get("minecraft:overworld").unwrap();
        let mut check = |ground: tuff_vanilla_data::Block, sky: u8, biome: &'static str| {
            let block = move |p: BlockPos| {
                Some(if p.y == 63 {
                    ground.default_state()
                } else {
                    tuff_vanilla_data::Block::Air.default_state()
                })
            };
            let light = move |_: BlockPos| Some((sky, 0));
            let level = super::super::spawning::SpawnLevel {
                block: &block,
                light: &light,
                sky_darken: 0,
                min_y: -64,
                sea_level: 63,
                dimension: overworld,
                thundering: false,
                biome: &move |_| Some(biome),
                seed: 0,
                surface_slime_chance: 0.0,
                difficulty: tuff_core::world::player::Difficulty::Normal,
                player_within: &|_, _| false,
            };
            spawn_rule(
                EntityType::PolarBear,
                &level,
                BlockPos::new(0, 64, 0),
                super::super::spawning::SpawnReason::Natural,
                &mut rng,
            )
        };
        assert!(check(
            tuff_vanilla_data::Block::GrassBlock,
            15,
            "minecraft:plains"
        ));
        assert!(!check(
            tuff_vanilla_data::Block::GrassBlock,
            4,
            "minecraft:plains"
        ));
        assert!(!check(
            tuff_vanilla_data::Block::Stone,
            15,
            "minecraft:plains"
        ));
    }
}
