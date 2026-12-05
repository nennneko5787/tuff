//! The alternate-current wire engine: a Rust port of Space Walker's
//! Alternate Current mod.
//!
//! The engine builds a graph of connected wires, finds the wires that
//! receive power from outside the network, and then spreads power through
//! the graph in a deterministic order. Wires are written to the world only
//! once, with their final power, and only after the whole network has been
//! evaluated.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use tuff_core::world::redstone::{
    Effect, Orientation, RedstoneLevel, UPDATE_CLIENTS, UPDATE_KNOWN_SHAPE, UPDATE_LIMIT,
};
use tuff_feature_builtin_vanilla_redstone::{Signals, wire::can_survive_on};
use tuff_vanilla_common::placement::step;
use tuff_vanilla_data::block::Facing;
use tuff_vanilla_data::{Block, BlockState};
use tuff_world_model::BlockPos;
use tuff_world_model::chunk::is_air;

const WEST: usize = 0;
const NORTH: usize = 1;
const EAST: usize = 2;
const SOUTH: usize = 3;
const DOWN: usize = 4;
const UP: usize = 5;

const DIRECTIONS: [Facing; 6] = [
    Facing::West,
    Facing::North,
    Facing::East,
    Facing::South,
    Facing::Down,
    Facing::Up,
];

const SHAPE_UPDATE_ORDER: [usize; 6] = [WEST, EAST, NORTH, SOUTH, DOWN, UP];

const POWER_MIN: i32 = 0;
const POWER_MAX: i32 = 15;
const POWER_STEP: i32 = 1;

/// Incoming power flow direction (a 4-bit set of cardinal directions) to
/// the direction power leaves the wire, or `-1` when ambiguous.
const FLOW_IN_TO_FLOW_OUT: [i32; 16] = [
    -1,
    WEST as i32,
    NORTH as i32,
    NORTH as i32,
    EAST as i32,
    -1,
    EAST as i32,
    NORTH as i32,
    SOUTH as i32,
    WEST as i32,
    -1,
    WEST as i32,
    SOUTH as i32,
    SOUTH as i32,
    EAST as i32,
    -1,
];

const DIRECT_NEIGHBORS: [[usize; 6]; 4] = [
    [WEST, EAST, NORTH, SOUTH, DOWN, UP],
    [NORTH, SOUTH, EAST, WEST, DOWN, UP],
    [EAST, WEST, SOUTH, NORTH, DOWN, UP],
    [SOUTH, NORTH, WEST, EAST, DOWN, UP],
];

const CARDINAL_NEIGHBORS: [[usize; 4]; 4] = [
    [WEST, EAST, NORTH, SOUTH],
    [NORTH, SOUTH, EAST, WEST],
    [EAST, WEST, SOUTH, NORTH],
    [SOUTH, NORTH, WEST, EAST],
];

fn opposite(dir: usize) -> usize {
    dir ^ (0b10 >> (dir >> 2))
}

fn dir_index(dir: Facing) -> usize {
    match dir {
        Facing::West => WEST,
        Facing::North => NORTH,
        Facing::East => EAST,
        Facing::South => SOUTH,
        Facing::Down => DOWN,
        Facing::Up => UP,
    }
}

fn horizontal_flow(flow: i32) -> usize {
    if (0..4).contains(&flow) {
        flow as usize
    } else {
        0
    }
}

/// One wire update the engine has been asked to perform.
#[derive(Clone, Copy)]
pub(crate) enum Request {
    /// A wire received a neighbour update.
    Updated {
        pos: BlockPos,
        state: BlockState,
        orientation: Option<Orientation>,
    },
    /// A wire was placed.
    Added { pos: BlockPos, state: BlockState },
    /// A wire was removed.
    Removed { pos: BlockPos, state: BlockState },
}

/// The per-region engine state. Only one update runs at a time; a wire
/// update that arrives while the engine is busy is queued and run by the
/// same handler once the current update finishes.
pub(crate) struct Engine {
    inner: Mutex<EngineInner>,
}

#[derive(Default)]
struct EngineInner {
    busy: bool,
    pending: VecDeque<Request>,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            inner: Mutex::new(EngineInner::default()),
        }
    }
}

struct Reset<'a>(&'a Mutex<EngineInner>);

impl Drop for Reset<'_> {
    fn drop(&mut self) {
        let mut inner = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.busy = false;
        inner.pending.clear();
    }
}

impl Engine {
    pub(crate) fn request(&self, level: &mut dyn RedstoneLevel, request: Request) {
        {
            let mut inner = self.lock();
            if inner.busy {
                inner.pending.push_back(request);
                return;
            }
            inner.busy = true;
        }
        let _reset = Reset(&self.inner);
        let mut request = request;
        loop {
            // A fresh handler per request: a request that returns early must
            // not leave arena nodes behind for the next queued one.
            WireHandler::default().handle(level, request);
            match self.lock().pending.pop_front() {
                Some(next) => request = next,
                None => return,
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, EngineInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Default)]
struct WireHandler {
    nodes: HashMap<BlockPos, usize>,
    arena: Vec<Node>,
    search: VecDeque<usize>,
    updates: PriorityQueue,
    updating: bool,
}

struct Node {
    pos: BlockPos,
    state: BlockState,
    invalid: bool,
    conductor: bool,
    source: bool,
    neighbors: [Option<usize>; 6],
    prev: Option<usize>,
    next: Option<usize>,
    priority: i32,
    neighbor_wire: Option<usize>,
    wire: Option<Wire>,
}

impl Node {
    fn block(pos: BlockPos, state: BlockState) -> Self {
        Self {
            pos,
            state,
            invalid: false,
            conductor: state.is_redstone_conductor(),
            source: state.is_signal_source(),
            neighbors: [None; 6],
            prev: None,
            next: None,
            priority: 0,
            neighbor_wire: None,
            wire: None,
        }
    }

    fn set(&mut self, pos: BlockPos, state: BlockState) {
        self.pos = pos;
        self.state = state;
        self.invalid = false;
        self.conductor = state.is_redstone_conductor();
        self.source = state.is_signal_source();
    }
}

struct Wire {
    current_power: i32,
    virtual_power: i32,
    external_power: i32,
    flow_in: u8,
    flow_dir: i32,
    added: bool,
    removed: bool,
    should_break: bool,
    root: bool,
    discovered: bool,
    searched: bool,
    connections: Vec<Connection>,
    connection_flow_dir: i32,
    flow_total: u8,
}

impl Wire {
    fn new(state: BlockState) -> Self {
        let power = i32::from(state.power().unwrap_or(0));
        Self {
            current_power: power,
            virtual_power: power,
            external_power: POWER_MIN - 1,
            flow_in: 0,
            flow_dir: 0,
            added: false,
            removed: false,
            should_break: false,
            root: false,
            discovered: false,
            searched: false,
            connections: Vec::new(),
            connection_flow_dir: -1,
            flow_total: 0,
        }
    }

    fn priority(&self) -> i32 {
        self.virtual_power.clamp(POWER_MIN, POWER_MAX)
    }

    fn offer_power(&mut self, power: i32, dir: usize) -> bool {
        if self.removed || self.should_break {
            return false;
        }
        if power == self.virtual_power {
            self.flow_in |= 1 << dir;
            return false;
        }
        if power > self.virtual_power {
            self.virtual_power = power;
            self.flow_in = 1 << dir;
            return true;
        }
        false
    }
}

#[derive(Clone, Copy)]
struct Connection {
    wire: usize,
    dir: usize,
    offer: bool,
    accept: bool,
}

impl WireHandler {
    fn handle(&mut self, level: &mut dyn RedstoneLevel, request: Request) {
        match request {
            Request::Updated {
                pos,
                state,
                orientation,
            } => {
                self.on_wire_updated(level, pos, state, orientation);
            }
            Request::Added { pos, state } => self.on_wire_added(level, pos, state),
            Request::Removed { pos, state } => self.on_wire_removed(level, pos, state),
        }
    }

    fn on_wire_updated(
        &mut self,
        level: &mut dyn RedstoneLevel,
        pos: BlockPos,
        state: BlockState,
        orientation: Option<Orientation>,
    ) {
        let wire = self.get_or_add_node(level, pos, Some(state));
        if self.arena[wire].wire.is_none() {
            return;
        }
        self.invalidate();
        let wire = self.revalidate_node(level, wire);
        if self.arena[wire].wire.is_none() {
            return;
        }
        self.find_roots(level, wire, orientation);
        self.try_update(level);
    }

    fn on_wire_added(&mut self, level: &mut dyn RedstoneLevel, pos: BlockPos, state: BlockState) {
        let wire = self.get_or_add_node(level, pos, Some(state));
        let Some(w) = self.arena[wire].wire.as_mut() else {
            return;
        };
        w.added = true;
        self.invalidate();
        let wire = self.revalidate_node(level, wire);
        if self.arena[wire].wire.is_none() {
            return;
        }
        self.find_root(level, wire, -1);
        self.try_update(level);
    }

    fn on_wire_removed(&mut self, level: &mut dyn RedstoneLevel, pos: BlockPos, state: BlockState) {
        let removed = self.nodes.remove(&pos);
        let wire = match removed {
            Some(node) if self.arena[node].wire.is_some() => node,
            _ => self.new_node(pos, state),
        };
        self.arena[wire].invalid = true;
        if let Some(w) = self.arena[wire].wire.as_mut() {
            w.removed = true;
        }
        if self.updating
            && self.arena[wire]
                .wire
                .as_ref()
                .is_some_and(|w| w.should_break)
        {
            return;
        }
        self.invalidate();
        self.find_root(level, wire, -1);
        self.try_update(level);
    }

    fn try_update(&mut self, level: &mut dyn RedstoneLevel) {
        if !self.search.is_empty() {
            self.update(level);
        }
        if !self.updating {
            self.nodes.clear();
            self.arena.clear();
            self.search.clear();
            self.updates = PriorityQueue::default();
        }
    }

    fn invalidate(&mut self) {
        if self.updating && !self.nodes.is_empty() {
            let nodes: Vec<usize> = self.nodes.values().copied().collect();
            for node in nodes {
                self.arena[node].invalid = true;
            }
        }
    }

    fn get_or_add_node(
        &mut self,
        level: &mut dyn RedstoneLevel,
        pos: BlockPos,
        state: Option<BlockState>,
    ) -> usize {
        if let Some(&node) = self.nodes.get(&pos) {
            if self.arena[node].invalid {
                return self.revalidate_node(level, node);
            }
            return node;
        }
        let state = state.unwrap_or_else(|| level.block(pos));
        let node = self.new_node(pos, state);
        self.nodes.insert(pos, node);
        node
    }

    fn new_node(&mut self, pos: BlockPos, state: BlockState) -> usize {
        let mut node = Node::block(pos, state);
        if state.block() == Block::RedstoneWire {
            node.wire = Some(Wire::new(state));
        }
        self.arena.push(node);
        self.arena.len() - 1
    }

    fn revalidate_node(&mut self, level: &mut dyn RedstoneLevel, node: usize) -> usize {
        if !self.arena[node].invalid {
            return node;
        }
        let pos = self.arena[node].pos;
        let state = level.block(pos);
        let was_wire = self.arena[node].wire.is_some();
        let is_wire = state.block() == Block::RedstoneWire;
        if was_wire != is_wire {
            let new = self.new_node(pos, state);
            self.nodes.insert(pos, new);
            return new;
        }
        self.arena[node].invalid = false;
        if is_wire {
            let wire = self.arena[node].wire.as_mut().expect("wire node");
            wire.root = false;
            wire.discovered = false;
            wire.searched = false;
        } else {
            self.arena[node].set(pos, state);
        }
        node
    }

    fn get_neighbor(&mut self, level: &mut dyn RedstoneLevel, node: usize, dir: usize) -> usize {
        if let Some(neighbor) = self.arena[node].neighbors[dir] {
            if !self.arena[neighbor].invalid {
                return neighbor;
            }
        }
        let pos = step(self.arena[node].pos, DIRECTIONS[dir]);
        let old = self.arena[node].neighbors[dir];
        let neighbor = self.get_or_add_node(level, pos, None);
        if Some(neighbor) != old {
            let opp = opposite(dir);
            self.arena[node].neighbors[dir] = Some(neighbor);
            self.arena[neighbor].neighbors[opp] = Some(node);
        }
        neighbor
    }

    fn find_roots(
        &mut self,
        level: &mut dyn RedstoneLevel,
        wire: usize,
        orientation: Option<Orientation>,
    ) {
        let mut bias = -1;
        if let Some(orientation) = orientation {
            let front = orientation.front();
            let dir = if front.is_horizontal() {
                front
            } else {
                orientation.up()
            };
            bias = dir_index(dir) as i32;
        }
        self.find_root(level, wire, bias);
        if !self.wire(wire).searched {
            return;
        }
        let flow = horizontal_flow(self.wire(wire).flow_dir);
        match orientation {
            None => {
                for dir in DIRECT_NEIGHBORS[flow] {
                    self.find_roots_around(level, wire, dir);
                }
            }
            Some(orientation) => {
                let dir = dir_index(orientation.front().opposite());
                self.find_roots_around(level, wire, dir);
            }
        }
    }

    fn find_roots_around(&mut self, level: &mut dyn RedstoneLevel, wire: usize, dir: usize) {
        let neighbor = self.get_neighbor(level, wire, dir);
        if !(self.arena[neighbor].conductor || self.arena[neighbor].source) {
            return;
        }
        let flow = horizontal_flow(self.wire(wire).flow_dir);
        for side in CARDINAL_NEIGHBORS[flow] {
            let candidate = self.get_neighbor(level, neighbor, side);
            if self.arena[candidate].wire.is_some() {
                self.find_root(level, candidate, side as i32);
            }
        }
    }

    fn find_root(&mut self, level: &mut dyn RedstoneLevel, wire: usize, discovery_dir: i32) {
        if self.wire(wire).discovered {
            return;
        }
        self.discover(level, wire);
        self.find_external_power(level, wire);
        self.find_power(level, wire, false);
        if self.needs_update(wire) {
            self.search_root(wire, discovery_dir);
        }
    }

    fn discover(&mut self, level: &mut dyn RedstoneLevel, wire: usize) {
        if self.wire(wire).discovered {
            return;
        }
        let pos = self.arena[wire].pos;
        let below = level.block(step(pos, Facing::Down));
        let should_break = {
            let w = self.wire(wire);
            !w.removed && !w.should_break && !can_survive_on(below)
        };
        {
            let w = self.wire_mut(wire);
            w.discovered = true;
            w.searched = false;
            if should_break {
                w.should_break = true;
            }
            w.virtual_power = w.current_power;
            w.external_power = POWER_MIN - 1;
        }
        self.set_connections(level, wire);
    }

    fn set_connections(&mut self, level: &mut dyn RedstoneLevel, owner: usize) {
        {
            let w = self.wire_mut(owner);
            w.connections.clear();
            w.connection_flow_dir = -1;
            w.flow_total = 0;
        }
        let below = self.get_neighbor(level, owner, DOWN);
        let below_conductor = self.arena[below].conductor;
        let above = self.get_neighbor(level, owner, UP);
        let above_conductor = self.arena[above].conductor;
        for dir in 0..4 {
            let neighbor = self.get_neighbor(level, owner, dir);
            if self.arena[neighbor].wire.is_some() {
                self.add_connection(owner, neighbor, dir, true, true);
            } else {
                let side_conductor = self.arena[neighbor].conductor;
                if !side_conductor {
                    let below = self.get_neighbor(level, neighbor, DOWN);
                    if self.arena[below].wire.is_some() {
                        self.add_connection(owner, below, dir, below_conductor, true);
                    }
                }
                if !above_conductor {
                    let above = self.get_neighbor(level, neighbor, UP);
                    if self.arena[above].wire.is_some() {
                        self.add_connection(owner, above, dir, true, side_conductor);
                    }
                }
            }
        }
        let flow_total = self.wire(owner).flow_total;
        if flow_total != 0 {
            self.wire_mut(owner).connection_flow_dir = FLOW_IN_TO_FLOW_OUT[flow_total as usize];
        }
    }

    fn add_connection(&mut self, owner: usize, wire: usize, dir: usize, offer: bool, accept: bool) {
        let w = self.wire_mut(owner);
        if w.connections.iter().all(|connection| connection.dir != dir) {
            w.flow_total |= 1 << dir;
        }
        w.connections.push(Connection {
            wire,
            dir,
            offer,
            accept,
        });
    }

    fn find_external_power(&mut self, level: &mut dyn RedstoneLevel, wire: usize) {
        let w = self.wire(wire);
        if w.removed || w.should_break || w.external_power >= POWER_MIN {
            return;
        }
        let external = self.get_external_power(level, wire);
        let w = self.wire_mut(wire);
        w.external_power = external;
        if w.external_power > w.virtual_power {
            w.virtual_power = w.external_power;
        }
    }

    fn get_external_power(&mut self, level: &mut dyn RedstoneLevel, wire: usize) -> i32 {
        let mut power = POWER_MIN;
        for dir in 0..6 {
            let neighbor = self.get_neighbor(level, wire, dir);
            if self.arena[neighbor].wire.is_some() {
                continue;
            }
            if self.arena[neighbor].conductor {
                power = power.max(self.get_direct_signal_to(level, neighbor));
            }
            if self.arena[neighbor].source {
                // The Java engine queries block signals with wire excluded,
                // so a neighbouring wire's weak power never becomes a strong
                // signal through a conductor here.
                let signal = Signals {
                    level: &*level,
                    wire: false,
                }
                .signal(self.arena[neighbor].pos, DIRECTIONS[dir]);
                power = power.max(i32::from(signal));
            }
            if power >= POWER_MAX {
                return POWER_MAX;
            }
        }
        power
    }

    fn get_direct_signal_to(&mut self, level: &mut dyn RedstoneLevel, node: usize) -> i32 {
        let mut power = POWER_MIN;
        for dir in 0..6 {
            let neighbor = self.get_neighbor(level, node, dir);
            if self.arena[neighbor].wire.is_some() {
                continue;
            }
            if self.arena[neighbor].source {
                let signal = Signals {
                    level: &*level,
                    wire: false,
                }
                .direct_signal(self.arena[neighbor].pos, DIRECTIONS[dir]);
                power = power.max(i32::from(signal));
                if power >= POWER_MAX {
                    return POWER_MAX;
                }
            }
        }
        power
    }

    fn find_power(&mut self, level: &mut dyn RedstoneLevel, wire: usize, ignore_searched: bool) {
        let external = self.wire(wire).external_power;
        {
            let w = self.wire_mut(wire);
            w.virtual_power = external;
            w.flow_in = 0;
        }
        if self.wire(wire).removed || self.wire(wire).should_break {
            return;
        }
        if external < POWER_MAX - POWER_STEP {
            self.find_wire_power(wire, ignore_searched);
        }
    }

    fn find_wire_power(&mut self, wire: usize, ignore_searched: bool) {
        let len = self.wire(wire).connections.len();
        for index in 0..len {
            let connection = self.wire(wire).connections[index];
            if !connection.accept {
                continue;
            }
            if !ignore_searched || !self.wire(connection.wire).searched {
                let power = (self.wire(connection.wire).virtual_power - POWER_STEP).max(POWER_MIN);
                self.offer_power(wire, power, opposite(connection.dir));
            }
        }
    }

    fn offer_power(&mut self, wire: usize, power: i32, dir: usize) -> bool {
        self.wire_mut(wire).offer_power(power, dir)
    }

    fn needs_update(&self, wire: usize) -> bool {
        let w = self.wire(wire);
        w.removed || w.should_break || w.virtual_power != w.current_power
    }

    fn search_root(&mut self, wire: usize, backup: i32) {
        let mut backup = backup;
        let connection_flow = self.wire(wire).connection_flow_dir;
        if connection_flow >= 0 {
            backup = connection_flow;
        } else if backup < 0 {
            backup = 0;
        }
        self.search_push(wire, true, backup);
    }

    fn search_push(&mut self, wire: usize, root: bool, flow: i32) {
        self.search.push_back(wire);
        let w = self.wire_mut(wire);
        w.root = root;
        w.searched = true;
        w.flow_dir = flow;
    }

    fn update(&mut self, level: &mut dyn RedstoneLevel) {
        self.search_network(level);
        self.depower_network(level);
        self.power_network(level);
    }

    fn search_network(&mut self, level: &mut dyn RedstoneLevel) {
        // The Java queue's iterator continues into wires appended while it
        // runs and leaves every wire in the queue; `depower_network` then
        // drains it. Walk the queue by index so it is not emptied here.
        let mut index = 0;
        while index < self.search.len() {
            let wire = self.search[index];
            index += 1;
            let flow = horizontal_flow(self.wire(wire).flow_dir);
            for dir in CARDINAL_NEIGHBORS[flow] {
                let len = self.wire(wire).connections.len();
                for connection_index in 0..len {
                    let connection = self.wire(wire).connections[connection_index];
                    if connection.dir != dir || !connection.offer {
                        continue;
                    }
                    let neighbor = connection.wire;
                    if self.wire(neighbor).searched {
                        continue;
                    }
                    self.discover(level, neighbor);
                    self.find_power(level, neighbor, false);
                    if self.wire(neighbor).virtual_power < self.wire(neighbor).current_power {
                        self.find_external_power(level, neighbor);
                    }
                    if self.needs_update(neighbor) {
                        self.search_push(neighbor, false, connection.dir as i32);
                    }
                }
            }
        }
    }

    fn depower_network(&mut self, level: &mut dyn RedstoneLevel) {
        while let Some(wire) = self.search.pop_front() {
            self.find_power(level, wire, true);
            let (root, removed, should_break, virtual_power) = {
                let w = self.wire(wire);
                (w.root, w.removed, w.should_break, w.virtual_power)
            };
            if root || removed || should_break || virtual_power > POWER_MIN {
                self.queue_wire(wire);
            } else {
                self.wire_mut(wire).virtual_power -= 1;
            }
        }
    }

    fn queue_wire(&mut self, wire: usize) {
        if self.needs_update(wire) {
            self.offer_update(wire);
        } else {
            self.find_power_flow(wire);
            self.transmit_power(wire);
        }
    }

    fn offer_update(&mut self, node: usize) {
        let priority = self.priority(node);
        self.updates.offer(node, priority, &mut self.arena);
    }

    fn find_power_flow(&mut self, wire: usize) {
        let flow_in = self.wire(wire).flow_in as usize;
        let flow = FLOW_IN_TO_FLOW_OUT[flow_in];
        if flow >= 0 {
            self.wire_mut(wire).flow_dir = flow;
        } else {
            let connection_flow = self.wire(wire).connection_flow_dir;
            if connection_flow >= 0 {
                self.wire_mut(wire).flow_dir = connection_flow;
            }
        }
    }

    fn transmit_power(&mut self, wire: usize) {
        let power = (self.wire(wire).virtual_power - POWER_STEP).max(POWER_MIN);
        let flow = horizontal_flow(self.wire(wire).flow_dir);
        for dir in CARDINAL_NEIGHBORS[flow] {
            let len = self.wire(wire).connections.len();
            for index in 0..len {
                let connection = self.wire(wire).connections[index];
                if connection.dir != dir || !connection.offer {
                    continue;
                }
                if self.offer_power(connection.wire, power, connection.dir) {
                    self.queue_wire(connection.wire);
                }
            }
        }
    }

    fn power_network(&mut self, level: &mut dyn RedstoneLevel) {
        if self.updating {
            return;
        }
        self.updating = true;
        while let Some(node) = self.updates.poll(&mut self.arena) {
            if self.arena[node].wire.is_some() {
                if !self.needs_update(node) {
                    continue;
                }
                self.find_power_flow(node);
                self.transmit_power(node);
                if self.set_power(level, node) {
                    self.queue_neighbors(level, node);
                    self.update_neighbor_shapes(level, node);
                }
            } else if self.arena[node].neighbor_wire.is_some() {
                self.update_block(level, node);
            }
        }
        self.updating = false;
    }

    fn set_power(&mut self, level: &mut dyn RedstoneLevel, wire: usize) -> bool {
        let pos = self.arena[wire].pos;
        if self.wire(wire).removed {
            return true;
        }
        let state = level.block(pos);
        // The wire node keeps the world's current state, as Java's
        // `WireNode.setPower` does before checking it is still a wire.
        self.arena[wire].state = state;
        if state.block() != Block::RedstoneWire {
            return false;
        }
        if self.wire(wire).should_break {
            level.effect(Effect::DropResources(pos, state));
            level.set_block(pos, Block::Air.default_state(), UPDATE_CLIENTS);
            return true;
        }
        let power = self.wire(wire).virtual_power.clamp(POWER_MIN, POWER_MAX) as u8;
        let new_state = state.with_power(power).unwrap_or(state);
        {
            let w = self.wire_mut(wire);
            w.current_power = i32::from(power);
        }
        self.arena[wire].state = new_state;
        if new_state == state {
            return false;
        }
        let flags = if self.wire(wire).added {
            UPDATE_CLIENTS
        } else {
            UPDATE_CLIENTS | UPDATE_KNOWN_SHAPE
        };
        level.set_block(pos, new_state, flags)
    }

    fn queue_neighbors(&mut self, level: &mut dyn RedstoneLevel, wire: usize) {
        let flow = horizontal_flow(self.wire(wire).flow_dir);
        let order = self.neighbor_order(level, wire, flow);
        for node in order {
            self.queue_neighbor(node, wire);
        }
    }

    fn queue_neighbor(&mut self, node: usize, wire: usize) {
        if self.arena[node].wire.is_none() && !is_air(self.arena[node].state) {
            self.arena[node].neighbor_wire = Some(wire);
            self.offer_update(node);
        }
    }

    fn neighbor_order(
        &mut self,
        level: &mut dyn RedstoneLevel,
        source: usize,
        forward: usize,
    ) -> Vec<usize> {
        let right = (forward + 1) & 3;
        let back = (forward + 2) & 3;
        let left = (forward + 3) & 3;

        let front = self.get_neighbor(level, source, forward);
        let rightward = self.get_neighbor(level, source, right);
        let backward = self.get_neighbor(level, source, back);
        let leftward = self.get_neighbor(level, source, left);
        let below = self.get_neighbor(level, source, DOWN);
        let above = self.get_neighbor(level, source, UP);

        let mut order = Vec::with_capacity(24);
        order.extend([front, backward, rightward, leftward, below, above]);
        order.push(self.get_neighbor(level, front, right));
        order.push(self.get_neighbor(level, backward, left));
        order.push(self.get_neighbor(level, front, left));
        order.push(self.get_neighbor(level, backward, right));
        order.push(self.get_neighbor(level, front, DOWN));
        order.push(self.get_neighbor(level, backward, UP));
        order.push(self.get_neighbor(level, front, UP));
        order.push(self.get_neighbor(level, backward, DOWN));
        order.push(self.get_neighbor(level, rightward, DOWN));
        order.push(self.get_neighbor(level, leftward, UP));
        order.push(self.get_neighbor(level, rightward, UP));
        order.push(self.get_neighbor(level, leftward, DOWN));
        order.push(self.get_neighbor(level, front, forward));
        order.push(self.get_neighbor(level, backward, back));
        order.push(self.get_neighbor(level, rightward, right));
        order.push(self.get_neighbor(level, leftward, left));
        order.push(self.get_neighbor(level, below, DOWN));
        order.push(self.get_neighbor(level, above, UP));
        order
    }

    fn update_neighbor_shapes(&mut self, level: &mut dyn RedstoneLevel, wire: usize) {
        let wire_pos = self.arena[wire].pos;
        let wire_state = self.arena[wire].state;
        for dir in SHAPE_UPDATE_ORDER {
            let neighbor = self.get_neighbor(level, wire, dir);
            if self.arena[neighbor].wire.is_some() || is_air(self.arena[neighbor].state) {
                continue;
            }
            let opp = opposite(dir);
            level.shape_update(
                DIRECTIONS[opp],
                self.arena[neighbor].pos,
                wire_pos,
                wire_state,
                UPDATE_CLIENTS,
                UPDATE_LIMIT,
            );
        }
    }

    fn update_block(&mut self, level: &mut dyn RedstoneLevel, node: usize) {
        let pos = self.arena[node].pos;
        let block = self.arena[node]
            .neighbor_wire
            .map_or(Block::RedstoneWire, |wire| self.arena[wire].state.block());
        level.neighbor_changed(pos, block);
    }

    fn priority(&self, node: usize) -> i32 {
        if let Some(wire) = &self.arena[node].wire {
            wire.priority()
        } else if let Some(neighbor_wire) = self.arena[node].neighbor_wire {
            // The priority the neighbouring wire was queued with, as the
            // Java `Node.priority()` reads its stored field.
            self.arena[neighbor_wire].priority
        } else {
            0
        }
    }

    fn wire(&self, node: usize) -> &Wire {
        self.arena[node].wire.as_ref().expect("wire node")
    }

    fn wire_mut(&mut self, node: usize) -> &mut Wire {
        self.arena[node].wire.as_mut().expect("wire node")
    }
}

/// A priority queue of nodes: highest power first, FIFO within a power
/// level. A node queued again with a new priority moves to its new place.
#[derive(Default)]
struct PriorityQueue {
    tails: [Option<usize>; 16],
    head: Option<usize>,
    tail: Option<usize>,
}

impl PriorityQueue {
    fn offer(&mut self, node: usize, priority: i32, nodes: &mut [Node]) -> bool {
        let priority = priority.clamp(POWER_MIN, POWER_MAX);
        if self.contains(node, nodes) {
            if nodes[node].priority == priority {
                return false;
            }
            self.remove(node, nodes);
        }
        self.insert(node, priority, nodes);
        true
    }

    fn poll(&mut self, nodes: &mut [Node]) -> Option<usize> {
        let node = self.head?;
        let next = nodes[node].next;
        match next {
            None => self.clear(nodes),
            Some(next) => {
                if nodes[node].priority != nodes[next].priority {
                    self.tails[nodes[node].priority as usize] = None;
                }
                nodes[node].next = None;
                nodes[next].prev = None;
                self.head = Some(next);
            }
        }
        Some(node)
    }

    fn clear(&mut self, nodes: &mut [Node]) {
        let mut current = self.head;
        while let Some(node) = current {
            let next = nodes[node].next;
            nodes[node].prev = None;
            nodes[node].next = None;
            current = next;
        }
        self.tails = [None; 16];
        self.head = None;
        self.tail = None;
    }

    fn contains(&self, node: usize, nodes: &[Node]) -> bool {
        self.head == Some(node) || nodes[node].prev.is_some()
    }

    fn remove(&mut self, node: usize, nodes: &mut [Node]) {
        let prev = nodes[node].prev;
        let next = nodes[node].next;
        let priority = nodes[node].priority;
        let is_head = self.head == Some(node);
        let is_tail = self.tail == Some(node);

        if is_tail || next.is_none() || nodes[next.unwrap()].priority != priority {
            if is_head || prev.is_none() || nodes[prev.unwrap()].priority != priority {
                self.tails[priority as usize] = None;
            } else {
                self.tails[priority as usize] = prev;
            }
        }

        if is_head {
            self.head = next;
        } else if let Some(prev) = prev {
            nodes[prev].next = next;
        }
        if is_tail {
            self.tail = prev;
        } else if let Some(next) = next {
            nodes[next].prev = prev;
        }

        nodes[node].prev = None;
        nodes[node].next = None;
    }

    fn insert(&mut self, node: usize, priority: i32, nodes: &mut [Node]) {
        nodes[node].priority = priority;
        match (self.head, self.tail) {
            (None, _) => {
                self.head = Some(node);
                self.tail = Some(node);
            }
            (Some(head), _) if priority > nodes[head].priority => {
                nodes[node].next = Some(head);
                nodes[head].prev = Some(node);
                self.head = Some(node);
            }
            (_, Some(tail)) if priority <= nodes[tail].priority => {
                nodes[tail].next = Some(node);
                nodes[node].prev = Some(tail);
                self.tail = Some(node);
            }
            (Some(_), Some(_)) => {
                let prev = self.find_prev(priority).expect("non-empty queue");
                let next = nodes[prev].next.expect("not the tail");
                nodes[prev].next = Some(node);
                nodes[node].prev = Some(prev);
                nodes[node].next = Some(next);
                nodes[next].prev = Some(node);
            }
            _ => unreachable!("the queue cannot be empty here"),
        }
        self.tails[priority as usize] = Some(node);
    }

    fn find_prev(&self, priority: i32) -> Option<usize> {
        for tail in self.tails.iter().skip(priority as usize) {
            if let Some(tail) = *tail {
                return Some(tail);
            }
        }
        None
    }
}
