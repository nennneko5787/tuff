//! Parrots: tamed with seeds, fly around, sit for their owner, and die if
//! fed a cookie, land on their owner's shoulder, and imitate the sounds of
//! mobs nearby. Cannot breed.

use rand::Rng;
use rand::rngs::StdRng;
use tuff_vanilla_data::damage_type;
use tuff_vanilla_data::registry::{EntityType, MobEffect, SoundEvent};
use tuff_vanilla_data::{Item, tag};

use super::control::MoveStyle;
use super::goal::{Flags, Goal, GoalSelector, reduced_delay};
use super::goals::{Float, FollowMob, FollowOwner, LookAtPlayer, Panic, Sit};
use super::navigation::NavKind;
use super::physics::block_pos;
use super::{Damage, MobCore, MobSounds, Species, data, random_pos};
use tuff_core::protocol::play::MetadataValue;
use tuff_core::world::effects::ActiveEffect;
use tuff_core::world::entity::{
    Culprit, Effect, EntityInteraction, InteractOutcome, TickContext, take,
};
use tuff_core::world::messages::HandEffect;
use tuff_item::item::ItemStack;
use tuff_nbt::{Compound, Tag};
use tuff_vanilla_data::entity::PathType;
use tuff_world_model::BlockPos;

const VARIANT: u8 = data::SPECIES + 2;
const TAME_CHANCE: f64 = 0.1;
const VARIANT_COUNT: i32 = 5;
const POISON_TICKS: i64 = 900;
/// Ticks a parrot must have lived (since it spawned or got off a
/// shoulder) before it may land on one.
const RIDE_COOLDOWN: u64 = 100;

/// A tamed parrot touching its owner asks to ride the owner's shoulder;
/// the owner's session decides whether there is room.
#[derive(Debug, Default)]
pub struct LandOnOwnersShoulder;

impl Goal for LandOnOwnersShoulder {
    fn flags(&self) -> Flags {
        Flags::NONE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        let Some(tame) = &mob.tame else { return false };
        let Some(owner) = tame.owner else {
            return false;
        };
        !tame.sitting
            && mob.tick_count > RIDE_COOLDOWN
            && cx.players.iter().any(|p| p.uuid == owner && p.perchable)
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(tame) = &mob.tame else { return };
        if tame.sitting || mob.leash.is_some() || !mob.is_alive() {
            return;
        }
        let Some(owner) = tame.owner else { return };
        let Some(player) = cx.players.iter().find(|p| p.uuid == owner) else {
            return;
        };
        if tuff_core::world::physics::intersects(mob.bounds(), player.bounds()) {
            cx.effects.push(Effect::SitOnShoulder { player: player.id });
        }
    }
}

const IMITATE_RANGE: f64 = 20.0;
const IMITATE_ODDS: i32 = 400;
const WANDER_INTERVAL: i32 = 120;
const WANDER_SPEED: f64 = 1.0;

/// Flies around, toward nearby trees, or to a random spot in the air.
#[derive(Debug, Default)]
struct ParrotWander {
    target: [f64; 3],
}

impl ParrotWander {
    fn tree_pos(mob: &MobCore, cx: &mut TickContext) -> Option<[f64; 3]> {
        let origin = block_pos(mob.base.position);
        let [x, y, z] = mob.base.position;
        let min = BlockPos::new(
            (x - 3.0).floor() as i32,
            (y - 6.0).floor() as i32,
            (z - 3.0).floor() as i32,
        );
        let max = BlockPos::new(
            (x + 3.0).floor() as i32,
            (y + 6.0).floor() as i32,
            (z + 3.0).floor() as i32,
        );
        let air = |pos: BlockPos| (cx.block)(pos).is_some_and(tuff_world_model::chunk::is_air);
        for candidate in BlockPos::between_closed(min, max) {
            if candidate == origin {
                continue;
            }
            let below = BlockPos::new(candidate.x, candidate.y - 1, candidate.z);
            let leafy = (cx.block)(below).is_some_and(|state| {
                tuff_datapack::tags::is(tuff_vanilla_data::tag::block::key::LEAVES, state.block())
                    || tuff_datapack::tags::is(
                        tuff_vanilla_data::tag::block::key::LOGS,
                        state.block(),
                    )
            });
            let above = BlockPos::new(candidate.x, candidate.y + 1, candidate.z);
            if leafy && air(candidate) && air(above) {
                return Some([
                    candidate.x as f64 + 0.5,
                    candidate.y as f64,
                    candidate.z as f64 + 0.5,
                ]);
            }
        }
        None
    }

    fn position(mob: &MobCore, cx: &mut TickContext) -> Option<[f64; 3]> {
        let mut target = if mob.body.in_water {
            random_pos::land_pos(mob, 15, 15, cx)
        } else {
            None
        };
        if cx.rng.r#gen::<f32>() >= 0.001
            && let Some(tree) = Self::tree_pos(mob, cx)
        {
            target = Some(tree);
        }
        target.or_else(|| random_pos::flying_pos(mob, super::ghast::view_vector(mob), cx))
    }
}

impl Goal for ParrotWander {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if mob.no_action_time >= 100 || cx.rng.gen_range(0..reduced_delay(WANDER_INTERVAL)) != 0 {
            return false;
        }
        match Self::position(mob, cx) {
            Some(target) => {
                self.target = target;
                true
            }
            None => false,
        }
    }

    fn can_continue(&mut self, mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        !mob.navigation.is_done()
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        mob.move_to_position(self.target, WANDER_SPEED, cx);
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        mob.navigation.stop();
    }
}

/// The sound a parrot makes for a mob of this kind, if it imitates it.
/// A happy ghast is imitated silently.
fn imitation(kind: EntityType) -> Option<Option<SoundEvent>> {
    use SoundEvent as S;
    Some(Some(match kind {
        EntityType::Blaze => S::EntityParrotImitateBlaze,
        EntityType::Bogged => S::EntityParrotImitateBogged,
        EntityType::Breeze => S::EntityParrotImitateBreeze,
        EntityType::CamelHusk => S::EntityParrotImitateCamelHusk,
        EntityType::CaveSpider | EntityType::Spider => S::EntityParrotImitateSpider,
        EntityType::Creaking => S::EntityParrotImitateCreaking,
        EntityType::Creeper => S::EntityParrotImitateCreeper,
        EntityType::Drowned => S::EntityParrotImitateDrowned,
        EntityType::ElderGuardian => S::EntityParrotImitateElderGuardian,
        EntityType::EnderDragon => S::EntityParrotImitateEnderDragon,
        EntityType::Endermite => S::EntityParrotImitateEndermite,
        EntityType::Evoker => S::EntityParrotImitateEvoker,
        EntityType::Frostbite => S::EntityParrotImitateFrostbite,
        EntityType::Ghast => S::EntityParrotImitateGhast,
        EntityType::HappyGhast => return Some(None),
        EntityType::Guardian => S::EntityParrotImitateGuardian,
        EntityType::Hoglin => S::EntityParrotImitateHoglin,
        EntityType::Husk => S::EntityParrotImitateHusk,
        EntityType::Illusioner => S::EntityParrotImitateIllusioner,
        EntityType::MagmaCube => S::EntityParrotImitateMagmaCube,
        EntityType::Parched => S::EntityParrotImitateParched,
        EntityType::Phantom => S::EntityParrotImitatePhantom,
        EntityType::Piglin => S::EntityParrotImitatePiglin,
        EntityType::PiglinBrute => S::EntityParrotImitatePiglinBrute,
        EntityType::Pillager => S::EntityParrotImitatePillager,
        EntityType::Ravager => S::EntityParrotImitateRavager,
        EntityType::Shulker => S::EntityParrotImitateShulker,
        EntityType::Silverfish => S::EntityParrotImitateSilverfish,
        EntityType::Skeleton => S::EntityParrotImitateSkeleton,
        EntityType::Slime => S::EntityParrotImitateSlime,
        EntityType::Stray => S::EntityParrotImitateStray,
        EntityType::Vex => S::EntityParrotImitateVex,
        EntityType::Vindicator => S::EntityParrotImitateVindicator,
        EntityType::Warden => S::EntityParrotImitateWarden,
        EntityType::Witch => S::EntityParrotImitateWitch,
        EntityType::Wither => S::EntityParrotImitateWither,
        EntityType::WitherSkeleton => S::EntityParrotImitateWitherSkeleton,
        EntityType::Zoglin => S::EntityParrotImitateZoglin,
        EntityType::Zombie => S::EntityParrotImitateZombie,
        EntityType::ZombieHorse => S::EntityParrotImitateZombieHorse,
        EntityType::ZombieNautilus => S::EntityParrotImitateZombieNautilus,
        EntityType::ZombieVillager => S::EntityParrotImitateZombieVillager,
        _ => return None,
    }))
}

/// Half the time, the sound of a random imitable mob within 20 blocks.
fn imitate_nearby(core: &MobCore, cx: &mut TickContext) -> Option<SoundEvent> {
    if !core.is_alive() || core.base.silent || cx.rng.gen_range(0..2) != 0 {
        return None;
    }
    let area = tuff_core::world::physics::inflate(core.bounds(), [IMITATE_RANGE; 3]);
    let heard: Vec<Option<SoundEvent>> = cx
        .entities
        .iter()
        .filter(|e| tuff_core::world::physics::intersects(e.bounds, area))
        .filter_map(|e| imitation(e.kind))
        .collect();
    if heard.is_empty() {
        return None;
    }
    heard[cx.rng.gen_range(0..heard.len())]
}

fn parrot_food(item: Item) -> bool {
    tuff_datapack::tags::is(tag::item::key::PARROT_FOOD, item)
}

fn poisonous(item: Item) -> bool {
    tuff_datapack::tags::is(tag::item::key::PARROT_POISONOUS_FOOD, item)
}

#[derive(Debug)]
pub struct Parrot {
    variant: i32,
}

impl Species for Parrot {
    fn create(rng: &mut StdRng) -> Self {
        Self {
            variant: rng.gen_range(0..VARIANT_COUNT),
        }
    }

    fn configure(core: &mut MobCore) {
        core.make_animal();
        core.make_tameable(data::SPECIES);
        core.omnidirectional_air = true;
        core.set_path_malus(PathType::FireInNeighbor, -1.0);
        core.set_path_malus(PathType::Fire, -1.0);
        core.set_path_malus(PathType::AvoidInAir, -1.0);
        core.navigation.kind = NavKind::Fly;
        core.move_style = MoveStyle::Flying {
            hovers: false,
            max_turn: 10.0,
        };
        let mut goals = GoalSelector::default();
        goals.add(0, Panic::new(1.25));
        goals.add(0, Float::new(core));
        goals.add(1, LookAtPlayer::new(8.0));
        goals.add(2, Sit);
        goals.add(2, FollowOwner::flying(1.0));
        goals.add(2, ParrotWander::default());
        goals.add(3, LandOnOwnersShoulder);
        goals.add(3, FollowMob::new(1.0, 3.0, 7.0));
        core.goals = goals;
    }

    fn load(&mut self, _core: &mut MobCore, nbt: &mut Compound) {
        if let Some(variant) = take(nbt, "Variant", |t| match *t {
            Tag::Int(v) => Some(v),
            _ => None,
        }) {
            self.variant = variant.clamp(0, VARIANT_COUNT - 1);
        }
    }

    fn save(&self, _core: &MobCore, out: &mut Compound) {
        out.insert("Variant", self.variant);
    }

    fn metadata(&self, core: &MobCore) -> Vec<(u8, MetadataValue)> {
        let mut values = core.tame_metadata();
        values.push((VARIANT, MetadataValue::VarInt(self.variant)));
        values
    }

    fn tick(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        if cx.rng.gen_range(0..IMITATE_ODDS) == 0
            && let Some(sound) = imitate_nearby(core, cx)
        {
            let pitch = (cx.rng.r#gen::<f32>() - cx.rng.r#gen::<f32>()) * 0.2 + 1.0;
            core.sound(sound, 0.7, pitch, cx);
        }
    }

    fn sounds(&self, _core: &MobCore) -> MobSounds {
        MobSounds {
            ambient: Some(SoundEvent::EntityParrotAmbient),
            hurt: Some(SoundEvent::EntityParrotHurt),
            death: Some(SoundEvent::EntityParrotDeath),
            step: Some(SoundEvent::EntityParrotStep),
            volume: 1.0,
        }
    }

    fn eating_sound(&self, _core: &MobCore) -> Option<SoundEvent> {
        Some(SoundEvent::EntityParrotEat)
    }

    fn is_food<M: tuff_item::item::Mode>(&self, _stack: &ItemStack<M>) -> bool {
        false
    }

    const RANDOM_BABIES: bool = false;

    fn interact(
        &mut self,
        core: &mut MobCore,
        interaction: &EntityInteraction,
        cx: &mut TickContext,
    ) -> InteractOutcome {
        let stack = interaction.stack.as_deref();
        let tamed = core.tame.as_ref().is_some_and(|t| t.is_tamed());
        if let Some(stack) = stack {
            if !tamed && parrot_food(stack.item()) {
                let pitch = (cx.rng.r#gen::<f32>() - cx.rng.r#gen::<f32>()) * 0.2 + 1.0;
                core.sound(SoundEvent::EntityParrotEat, 1.0, pitch, cx);
                if core.try_tame(interaction.player_uuid, TAME_CHANCE, cx) {
                    core.set_sitting(false);
                }
                return Some(HandEffect::Consume(1));
            }
            if poisonous(stack.item()) {
                core.add_effect(ActiveEffect::timed(MobEffect::Poison, POISON_TICKS, 0));
                if interaction.creative || !core.base.invulnerable {
                    let name = cx
                        .players
                        .iter()
                        .find(|p| p.id == interaction.player || p.uuid == interaction.player_uuid)
                        .map_or("", |p| p.name);
                    core.pending_blamed_hurts.push((
                        f32::MAX,
                        &damage_type::PLAYER_ATTACK,
                        Culprit::player(interaction.player, interaction.player_uuid, name),
                    ));
                }
                return Some(HandEffect::Consume(1));
            }
        }
        if tamed && core.is_owner(interaction.player_uuid) && core.base.on_ground {
            let sitting = !core.tame.as_ref().is_some_and(|t| t.sitting);
            core.set_sitting(sitting);
            return Some(HandEffect::None);
        }
        None
    }

    fn before_hurt(&mut self, core: &mut MobCore, damage: &Damage, _cx: &mut TickContext) -> bool {
        if damage.kind == &damage_type::FALL {
            return false;
        }
        core.set_sitting(false);
        true
    }

    fn experience(&self, _core: &MobCore, rng: &mut StdRng) -> i32 {
        1 + rng.gen_range(0..3)
    }

    fn remove_when_far_away(&self, _core: &MobCore) -> bool {
        false
    }
}

/// Registers the parrot's loader.
pub fn register(registry: &mut tuff_core::world::entity::Registry) {
    registry.register(EntityType::Parrot, super::load::<Parrot>);
    registry.register_spawn_rule(EntityType::Parrot, super::spawning::parrot_rule);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::with_context;

    fn interaction(owner: u128, item: Option<Item>) -> EntityInteraction {
        EntityInteraction {
            player: 1,
            player_uuid: owner,
            position: [0.0; 3],
            location: [0.0; 3],
            stack: item.map(|item| tuff_item::item::ItemSnapshot::new(item, 1)),
            hand: tuff_core::world::entity::HandOffer::new(
                (item.map(|item| tuff_item::item::ItemSnapshot::new(item, 1)))
                    .as_deref()
                    .map(tuff_item::item::ItemStack::test_copy),
            ),
            off_hand: false,
            creative: false,
            sneaking: false,
            riding: false,
            hero: None,
        }
    }

    fn entity(kind: EntityType, x: f64) -> tuff_core::world::entity::EntitySummary {
        tuff_core::world::entity::EntitySummary {
            id: 9,
            uuid: 99,
            kind,
            position: [x, 64.0, 0.5],
            velocity: [0.0; 3],
            yaw: 0.0,
            bounds: [x - 0.3, 64.0, 0.2, x + 0.3, 66.0, 0.8],
            living: None,
            pickable: true,
            item: None,
            vehicle: None,
            carries: false,
            ominous_banner: false,
            blue_sheep: false,
        }
    }

    fn heard(entities: &[tuff_core::world::entity::EntitySummary]) -> Vec<SoundEvent> {
        let mut sounds = Vec::new();
        crate::tests::with_entities(entities, |core, cx| {
            core.base.position = [0.5, 64.0, 0.5];
            for _ in 0..200 {
                sounds.extend(imitate_nearby(core, cx));
            }
        });
        sounds
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_parrot_imitates_imitable_mobs_within_twenty_blocks_only() {
        let near = heard(&[entity(EntityType::Creeper, 10.0)]);
        assert!(!near.is_empty());
        assert!(
            near.iter()
                .all(|s| *s == SoundEvent::EntityParrotImitateCreeper)
        );
        assert!(heard(&[entity(EntityType::Creeper, 30.0)]).is_empty());
        assert!(heard(&[entity(EntityType::Cow, 5.0)]).is_empty());
        assert!(heard(&[entity(EntityType::HappyGhast, 5.0)]).is_empty());
    }

    #[tuff_core::watchdog]
    #[test]
    fn parrot_data_indices_match_the_dumped_layout() {
        let layout = EntityType::Parrot.data_layout();
        assert_eq!(layout.len(), VARIANT as usize + 1);
        assert_eq!(
            layout[data::SPECIES as usize],
            MetadataValue::Byte(0).type_id() as u8
        );
        assert_eq!(
            layout[(data::SPECIES + 1) as usize],
            MetadataValue::OptionalUuid(None).type_id() as u8
        );
        assert_eq!(
            layout[VARIANT as usize],
            MetadataValue::VarInt(0).type_id() as u8
        );
    }

    #[tuff_core::watchdog]
    #[test]
    fn seeds_tame_it_then_the_owner_can_sit_it_and_a_cookie_kills_it() {
        with_context(|core, cx| {
            Parrot::configure(core);
            let mut parrot = Parrot::create(cx.rng);

            let mut tamed = false;
            for _ in 0..100 {
                let effect = parrot.interact(core, &interaction(1, Some(Item::WheatSeeds)), cx);
                assert!(matches!(effect, Some(HandEffect::Consume(1))));
                if core.tame.as_ref().unwrap().is_tamed() {
                    tamed = true;
                    assert!(
                        !core.tame.as_ref().unwrap().sitting,
                        "taming does not order it to sit"
                    );
                    break;
                }
            }
            assert!(tamed, "1/10 chance should succeed within 100 attempts");

            let effect = parrot.interact(core, &interaction(2, None), cx);
            assert!(effect.is_none(), "a stranger cannot command it");

            core.base.on_ground = false;
            assert!(parrot.interact(core, &interaction(1, None), cx).is_none());
            core.base.on_ground = true;
            let effect = parrot.interact(core, &interaction(1, None), cx);
            assert!(matches!(effect, Some(HandEffect::None)));
            assert!(core.tame.as_ref().unwrap().sitting);

            let cookie = interaction(1, Some(Item::Cookie));
            let effect = parrot.interact(core, &cookie, cx);
            assert!(matches!(effect, Some(HandEffect::Consume(1))));
            assert_eq!(core.effects.amplifier(MobEffect::Poison), Some(0));
            assert!(
                core.pending_effects.iter().any(|change| {
                    matches!(
                        change,
                        tuff_core::world::effects::EffectChange::Added(effect)
                            | tuff_core::world::effects::EffectChange::Updated(effect)
                            if effect.effect == MobEffect::Poison
                    )
                }),
                "the poison is broadcast to viewers"
            );
            assert!(
                core.pending_blamed_hurts
                    .iter()
                    .any(|(amount, kind, culprit)| {
                        *amount == f32::MAX
                            && *kind == &damage_type::PLAYER_ATTACK
                            && culprit.player_name() == Some("")
                    }),
                "a cookie is a lethal player attack"
            );

            core.pending_blamed_hurts.clear();
            core.base.invulnerable = true;
            let effect = parrot.interact(core, &cookie, cx);
            assert!(matches!(effect, Some(HandEffect::Consume(1))));
            assert!(
                core.pending_blamed_hurts.is_empty(),
                "an invulnerable parrot ignores a non-creative cookie"
            );
            let mut creative_cookie = interaction(1, Some(Item::Cookie));
            creative_cookie.creative = true;
            let effect = parrot.interact(core, &creative_cookie, cx);
            assert!(matches!(effect, Some(HandEffect::Consume(1))));
            assert!(
                core.pending_blamed_hurts.iter().any(|(amount, kind, _)| {
                    *amount == f32::MAX && *kind == &damage_type::PLAYER_ATTACK
                }),
                "a creative player's cookie still hurts an invulnerable parrot"
            );

            core.base.invulnerable = false;
            core.set_sitting(true);
            assert!(
                !parrot.before_hurt(core, &Damage::of(&damage_type::FALL), cx),
                "parrots take no fall damage"
            );
            assert!(
                core.tame.as_ref().unwrap().sitting,
                "fall immunity leaves the sit order alone"
            );
            assert!(parrot.before_hurt(core, &Damage::of(&damage_type::GENERIC), cx));
            assert!(
                !core.tame.as_ref().unwrap().sitting,
                "being hurt clears the sit order"
            );
        });
    }
}
