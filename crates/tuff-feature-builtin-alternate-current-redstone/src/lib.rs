//! Alternate Current redstone: replaces the vanilla wire update algorithm
//! with Space Walker's Alternate Current engine, selectable at runtime with
//! `tuff.redstone.implementation = "alternate-current"`.
//!
//! Every other block keeps the vanilla behaviour table. Only
//! [`Block::RedstoneWire`] is replaced, so the feature composes with
//! datapack redstone experiments and with any later feature that wraps the
//! table again.

use std::sync::Arc;

use tuff_core::feature::{Feature, LoadContext};
use tuff_core::world::redstone::{BlockBehavior, BlockBehaviors, Reader, RedstoneLevel};
use tuff_item::item::ItemStack;
use tuff_item::load::{LoadError, Phase};
use tuff_vanilla_common::placement::step;
use tuff_vanilla_data::block::Facing;
use tuff_vanilla_data::{Block, BlockState};
use tuff_world_model::BlockPos;

mod engine;

use engine::{Engine, Request};

/// Registers the alternate-current wire engine.
pub struct AlternateCurrentRedstoneFeature;

impl Feature for AlternateCurrentRedstoneFeature {
    fn id(&self) -> &'static str {
        "alternate-current-redstone"
    }

    fn load(&self, cx: &mut LoadContext) -> Result<(), LoadError> {
        if cx.phase() == Phase::Content {
            let id = cx.feature_id();
            let inner = cx.registries().block_behaviors.get().cloned();
            let Some(inner) = inner else {
                return Err(cx.error(
                    "alternate-current-redstone must load after vanilla-redstone",
                ));
            };
            cx.registries()
                .block_behaviors
                .replace(id, Arc::new(AcTable { inner }))?;
        }
        Ok(())
    }
}

/// The vanilla behaviour table with only redstone wire replaced.
struct AcTable {
    inner: Arc<dyn BlockBehaviors>,
}

impl BlockBehaviors for AcTable {
    fn get(&self, block: Block) -> &'static dyn BlockBehavior {
        if block == Block::RedstoneWire {
            &WIRE
        } else {
            self.inner.get(block)
        }
    }

    fn best_neighbour_signal(&self, level: &dyn Reader, pos: BlockPos) -> u8 {
        self.inner.best_neighbour_signal(level, pos)
    }

    fn fill_signal(&self, slots: &[&Option<ItemStack>]) -> u8 {
        self.inner.fill_signal(slots)
    }
}

/// The vanilla wire behaviour, used for shape/connection rules and as the
/// fallback when the vanilla implementation is selected.
fn vanilla_wire() -> &'static dyn tuff_feature_builtin_vanilla_redstone::SignalBehavior {
    tuff_feature_builtin_vanilla_redstone::behaviour(Block::RedstoneWire)
}

/// The engine state for this level, created on first use.
fn engine(level: &mut dyn RedstoneLevel) -> Arc<Engine> {
    if let Some(state) = level.alternate_current_state() {
        if let Ok(engine) = state.downcast::<Engine>() {
            return engine;
        }
    }
    let engine = Arc::new(Engine::default());
    level.set_alternate_current_state(engine.clone());
    engine
}

struct AcWire;

static WIRE: AcWire = AcWire;

impl BlockBehavior for AcWire {
    fn neighbor_changed(
        &self,
        level: &mut dyn RedstoneLevel,
        pos: BlockPos,
        state: BlockState,
        source: Block,
    ) {
        if !level.redstone_alternate() {
            vanilla_wire().neighbor_changed(level, pos, state, source);
            return;
        }
        let orientation = level.incoming_orientation();
        let engine = engine(level);
        engine.request(
            level,
            Request::Updated {
                pos,
                state,
                orientation,
            },
        );
    }

    fn on_place(
        &self,
        level: &mut dyn RedstoneLevel,
        pos: BlockPos,
        state: BlockState,
        old: BlockState,
        moved: bool,
    ) {
        if !level.redstone_alternate() {
            vanilla_wire().on_place(level, pos, state, old, moved);
            return;
        }
        if old.block() == Block::RedstoneWire {
            return;
        }
        let engine = engine(level);
        engine.request(level, Request::Added { pos, state });
        for direction in [Facing::Up, Facing::Down] {
            level.update_neighbors_at(step(pos, direction), Block::RedstoneWire);
        }
        tuff_feature_builtin_vanilla_redstone::wire::update_neighbors_of_neighboring_wires(
            level, pos,
        );
    }

    fn after_removal(
        &self,
        level: &mut dyn RedstoneLevel,
        pos: BlockPos,
        state: BlockState,
        moved: bool,
    ) {
        if !level.redstone_alternate() {
            vanilla_wire().after_removal(level, pos, state, moved);
            return;
        }
        if moved {
            return;
        }
        for direction in tuff_feature_builtin_vanilla_redstone::DIRECTIONS {
            level.update_neighbors_at(step(pos, direction), Block::RedstoneWire);
        }
        let engine = engine(level);
        engine.request(level, Request::Removed { pos, state });
        tuff_feature_builtin_vanilla_redstone::wire::update_neighbors_of_neighboring_wires(
            level, pos,
        );
    }

    fn update_shape(
        &self,
        level: &mut dyn RedstoneLevel,
        pos: BlockPos,
        state: BlockState,
        direction: Facing,
        neighbour: BlockState,
    ) -> Option<BlockState> {
        vanilla_wire().update_shape(level, pos, state, direction, neighbour)
    }

    fn update_indirect_shapes(
        &self,
        level: &mut dyn RedstoneLevel,
        pos: BlockPos,
        state: BlockState,
        flags: u32,
        limit: u32,
    ) {
        vanilla_wire().update_indirect_shapes(level, pos, state, flags, limit);
    }

    fn placement(&self, level: &dyn Reader, pos: BlockPos, state: BlockState) -> BlockState {
        vanilla_wire().placement(level, pos, state)
    }

    fn used(&self, level: &mut dyn RedstoneLevel, pos: BlockPos, state: BlockState) -> bool {
        vanilla_wire().used(level, pos, state)
    }
}
