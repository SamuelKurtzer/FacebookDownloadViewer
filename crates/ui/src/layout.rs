//! Force-directed layout with Barnes-Hut repulsion, run on a worker thread.
//!
//! The UI thread never blocks on layout: it publishes a filtered node/edge set and reads
//! whatever positions exist at paint time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub const ZERO: Vec2 = Vec2 { x: 0.0, y: 0.0 };

    fn len(self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }
}

impl std::ops::Add for Vec2 {
    type Output = Vec2;
    fn add(self, o: Vec2) -> Vec2 {
        Vec2 { x: self.x + o.x, y: self.y + o.y }
    }
}

impl std::ops::Sub for Vec2 {
    type Output = Vec2;
    fn sub(self, o: Vec2) -> Vec2 {
        Vec2 { x: self.x - o.x, y: self.y - o.y }
    }
}

impl std::ops::Mul<f32> for Vec2 {
    type Output = Vec2;
    fn mul(self, s: f32) -> Vec2 {
        Vec2 { x: self.x * s, y: self.y * s }
    }
}

/// A layout problem: the subset of the graph currently visible.
pub struct LayoutInput {
    pub count: usize,
    /// (a, b, weight) over local indices.
    pub edges: Vec<(u32, u32, f32)>,
    /// Repulsion strength per node, scaled by degree so hubs claim more space.
    pub mass: Vec<f32>,
}

pub struct LayoutState {
    pub positions: Mutex<Vec<Vec2>>,
    /// Bumped whenever positions change, so the renderer knows to rebuild its mesh.
    pub version: std::sync::atomic::AtomicU64,
    /// Set by the UI to ask the worker to abandon the current problem.
    pub cancel: AtomicBool,
    pub running: AtomicBool,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            positions: Mutex::new(Vec::new()),
            version: std::sync::atomic::AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            running: AtomicBool::new(false),
        }
    }
}

const THETA: f32 = 0.9;
const REPULSION: f32 = 900.0;
const ATTRACTION: f32 = 0.02;
const CENTRE_PULL: f32 = 0.004;
const MAX_STEP: f32 = 40.0;

/// Deterministic ring seed. A random start makes runs unreproducible and, worse, makes
/// the graph jump every time a filter changes.
fn seed(n: usize) -> Vec<Vec2> {
    let r = 40.0 * (n as f32).sqrt().max(1.0);
    (0..n)
        .map(|i| {
            // Golden-angle spiral: spreads nodes evenly rather than in one thin ring.
            let a = i as f32 * 2.399_963_2;
            let d = r * ((i as f32 + 0.5) / n as f32).sqrt();
            Vec2 { x: d * a.cos(), y: d * a.sin() }
        })
        .collect()
}

/// Run layout to convergence (or until cancelled), publishing positions as it goes.
pub fn run(input: LayoutInput, state: Arc<LayoutState>, iterations: usize, repaint: impl Fn()) {
    let n = input.count;
    let mut pos = seed(n);
    *state.positions.lock().unwrap() = pos.clone();
    state.version.fetch_add(1, Ordering::Relaxed);

    if n <= 1 {
        state.running.store(false, Ordering::Relaxed);
        repaint();
        return;
    }

    let mut vel = vec![Vec2::ZERO; n];
    for step in 0..iterations {
        if state.cancel.load(Ordering::Relaxed) {
            break;
        }
        // Simulated annealing: large early moves, small late ones.
        let cooling = 1.0 - (step as f32 / iterations as f32);
        let damping = 0.85;

        let tree = QuadTree::build(&pos, &input.mass);
        let mut force = vec![Vec2::ZERO; n];

        for i in 0..n {
            force[i] = tree.force_on(pos[i], input.mass[i]);
            // Gentle pull toward the origin keeps disconnected components from drifting
            // away to infinity, which repulsion alone guarantees they would.
            force[i] = force[i] - pos[i] * CENTRE_PULL;
        }

        for &(a, b, w) in &input.edges {
            let (a, b) = (a as usize, b as usize);
            if a >= n || b >= n {
                continue;
            }
            let d = pos[b] - pos[a];
            let dist = d.len().max(0.01);
            // Log-scaled so a 40k-message thread does not out-pull everything else.
            let strength = ATTRACTION * (1.0 + w.max(0.0)).ln() * dist;
            let f = d * (strength / dist);
            force[a] = force[a] + f;
            force[b] = force[b] - f;
        }

        for i in 0..n {
            vel[i] = (vel[i] + force[i]) * damping;
            let speed = vel[i].len();
            let cap = MAX_STEP * cooling.max(0.05);
            if speed > cap {
                vel[i] = vel[i] * (cap / speed);
            }
            pos[i] = pos[i] + vel[i];
        }

        // Publishing every frame would thrash the mutex; every few steps is enough to
        // look continuous.
        if step % 4 == 0 || step + 1 == iterations {
            *state.positions.lock().unwrap() = pos.clone();
            state.version.fetch_add(1, Ordering::Relaxed);
            repaint();
        }
    }

    *state.positions.lock().unwrap() = pos;
    state.version.fetch_add(1, Ordering::Relaxed);
    state.running.store(false, Ordering::Relaxed);
    repaint();
}

// ------------------------------------------------------------------ Barnes-Hut

/// Quadtree over node positions. Repulsion is O(n log n) instead of O(n²) — at ~18k
/// nodes the difference is seconds per frame versus milliseconds.
struct QuadTree {
    nodes: Vec<TreeNode>,
}

#[derive(Clone)]
struct TreeNode {
    centre: Vec2,
    mass: f32,
    /// Half-width of this cell.
    half: f32,
    /// Child indices, or `u32::MAX` for empty.
    children: [u32; 4],
    is_leaf: bool,
}

const EMPTY: u32 = u32::MAX;

impl QuadTree {
    fn build(pos: &[Vec2], mass: &[f32]) -> QuadTree {
        let mut min = Vec2 { x: f32::MAX, y: f32::MAX };
        let mut max = Vec2 { x: f32::MIN, y: f32::MIN };
        for p in pos {
            min.x = min.x.min(p.x);
            min.y = min.y.min(p.y);
            max.x = max.x.max(p.x);
            max.y = max.y.max(p.y);
        }
        let centre = Vec2 { x: (min.x + max.x) * 0.5, y: (min.y + max.y) * 0.5 };
        let half = ((max.x - min.x).max(max.y - min.y) * 0.5).max(1.0) + 1.0;

        let mut tree = QuadTree {
            nodes: vec![TreeNode { centre, mass: 0.0, half, children: [EMPTY; 4], is_leaf: true }],
        };
        // Root's `centre` doubles as the cell centre until it accumulates mass, so track
        // cell geometry separately during insertion.
        let mut cells = vec![(centre, half)];
        for (i, p) in pos.iter().enumerate() {
            tree.insert(0, *p, mass[i], &mut cells, 0);
        }
        tree
    }

    fn insert(&mut self, idx: usize, p: Vec2, m: f32, cells: &mut Vec<(Vec2, f32)>, depth: u32) {
        // Accumulate centre of mass on the way down.
        let node = &mut self.nodes[idx];
        let total = node.mass + m;
        node.centre = if total > 0.0 {
            Vec2 {
                x: (node.centre.x * node.mass + p.x * m) / total,
                y: (node.centre.y * node.mass + p.y * m) / total,
            }
        } else {
            node.centre
        };
        node.mass = total;

        // Depth cap: coincident points would otherwise subdivide forever.
        if depth > 24 {
            return;
        }

        let (cell_centre, cell_half) = cells[idx];
        if self.nodes[idx].is_leaf {
            // First point in this cell: it becomes the leaf's mass, no subdivision yet.
            if self.nodes[idx].mass <= m + f32::EPSILON {
                return;
            }
            self.nodes[idx].is_leaf = false;
        }

        let q = quadrant(cell_centre, p);
        let child = self.nodes[idx].children[q];
        let child = if child == EMPTY {
            let h = cell_half * 0.5;
            let c = Vec2 {
                x: cell_centre.x + if q & 1 == 0 { -h } else { h },
                y: cell_centre.y + if q & 2 == 0 { -h } else { h },
            };
            let new = self.nodes.len() as u32;
            self.nodes.push(TreeNode {
                centre: c,
                mass: 0.0,
                half: h,
                children: [EMPTY; 4],
                is_leaf: true,
            });
            cells.push((c, h));
            self.nodes[idx].children[q] = new;
            new
        } else {
            child
        };
        self.insert(child as usize, p, m, cells, depth + 1);
    }

    fn force_on(&self, p: Vec2, m: f32) -> Vec2 {
        let mut f = Vec2::ZERO;
        let mut stack = vec![0usize];
        while let Some(i) = stack.pop() {
            let node = &self.nodes[i];
            if node.mass <= 0.0 {
                continue;
            }
            let d = p - node.centre;
            let dist = d.len().max(0.5);
            // Barnes-Hut criterion: treat a distant cell as a single point mass.
            if node.is_leaf || (node.half * 2.0 / dist) < THETA {
                let mag = REPULSION * m * node.mass / (dist * dist);
                f = f + d * (mag / dist);
            } else {
                for &c in &node.children {
                    if c != EMPTY {
                        stack.push(c as usize);
                    }
                }
            }
        }
        f
    }
}

fn quadrant(centre: Vec2, p: Vec2) -> usize {
    (if p.x >= centre.x { 1 } else { 0 }) | (if p.y >= centre.y { 2 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_is_deterministic_and_spread() {
        let a = seed(50);
        let b = seed(50);
        assert_eq!(a.len(), 50);
        assert_eq!(a[7], b[7]);
        // Not all stacked at the origin.
        assert!(a.iter().any(|p| p.len() > 1.0));
    }

    #[test]
    fn repulsion_pushes_two_nodes_apart() {
        let pos = vec![Vec2 { x: -1.0, y: 0.0 }, Vec2 { x: 1.0, y: 0.0 }];
        let mass = vec![1.0, 1.0];
        let tree = QuadTree::build(&pos, &mass);
        let f = tree.force_on(pos[0], 1.0);
        // Left node must be pushed further left.
        assert!(f.x < 0.0, "expected leftward force, got {f:?}");
    }

    #[test]
    fn connected_nodes_end_up_closer_than_unconnected_ones() {
        // Three nodes: 0-1 joined by an edge, 2 isolated.
        let input = LayoutInput { count: 3, edges: vec![(0, 1, 5.0)], mass: vec![1.0, 1.0, 1.0] };
        let state = Arc::new(LayoutState::default());
        run(input, state.clone(), 300, || {});
        let p = state.positions.lock().unwrap();
        let joined = (p[0] - p[1]).len();
        let apart = (p[0] - p[2]).len();
        assert!(joined < apart, "joined {joined} should be under apart {apart}");
    }

    #[test]
    fn coincident_points_do_not_blow_the_stack() {
        // Every node at the same spot: insertion must hit the depth cap, not recurse
        // until it overflows.
        let pos = vec![Vec2::ZERO; 200];
        let mass = vec![1.0; 200];
        let tree = QuadTree::build(&pos, &mass);
        assert!(tree.nodes[0].mass > 0.0);
    }
}
