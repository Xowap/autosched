//! Hierarchical surplus round robin (spec 04 §Hierarchical surplus round robin).
//!
//! # Algorithm
//!
//! The scheduling tree is simulated node by node. Every bucket keeps one
//! surplus counter `SC_c` per child `c` and the *visit order of its current
//! round*. A *visit step* of a bucket:
//!
//! 1. picks the next child `c` of the round's visit order (starting a new round
//!    when the previous one is done: the active children **in queue order**,
//!    i.e. the input order of the tree — `position`, spec 04 §Inputs);
//! 2. charges it a quantum `Q_c = quantum_hours · w_c / Σ w_active_siblings`,
//!    where the weights are recomputed from the current simulation state;
//! 3. while `SC_c < 0` and `c` is still active, emits one packet from `c` and
//!    credits the packet size back: `SC_c += packet_hours`.
//!
//! The order is what makes the suggestion list the *user's queue*: the queue
//! is the order the user dragged the tickets into (08 §Work buckets), and
//! Linear priority only decided where a newly placed sequence was inserted.
//! Weights never reorder a round; they set the quantum each child is charged
//! and, through the initial surplus, whether an over-served child is skipped.
//! Because a visit credits the whole packet back, a child whose quantum is
//! smaller than one packet is not served again until that credit drains, which
//! is how the weights give a heavier child the larger share of the horizon.
//!
//! Emitting a packet from a child is recursive: a bucket child runs one visit
//! step of *its own* SRR (which typically — but not always — returns a single
//! packet); a sequence child emits one slice of its current head. Weights,
//! and therefore quanta, are recomputed before every visit/packet, so urgency
//! changes (remaining hours decrease) feed back into the schedule immediately.
//!
//! Initial surplus comes from history: for every child `c` of a bucket with
//! total served hours `T`, `fair_c = T · w_c / Σw`, and
//! `SC_c = clamp(γ · (served_c − fair_c), −3·quantum, +3·quantum)`. Negative
//! means overlooked (goes first), positive means over-served (waits).
//!
//! The driver keeps taking visit steps of the implicit root (an
//! unweighted bucket, weight 1) until `max_suggestions` packets were emitted,
//! the simulated horizon was reached, or nothing is active anymore. Buckets
//! with weight `0` and their whole subtree are dropped before the simulation.
//!
//! Everything is pure and deterministic: floating point operations only, no
//! hashing, and the input order of the tree is the visit order.

use crate::schedule::deadlines::{self, Promotion};
use crate::schedule::explain::{self, ReasonContext};
use crate::schedule::params::StrategyParams;
use crate::schedule::types::{
    BucketWeight, DeadlineMath, FocusHours, HardSeq, HeadInfo, SchedNode, Suggestion,
};
use crate::schedule::weights;
use crate::sequence::{Deadline, DeadlineWork};

/// Tolerance below which a remaining duration counts as exhausted.
const EPS: f64 = 1e-9;

/// Runtime mirror of [`SchedNode`].
enum RtNode {
    Bucket(RtBucket),
    Seq(RtSeq),
}

struct RtBucket {
    weight: u32,
    children: Vec<usize>,
    /// Surplus counter per child slot (same indices as `children`).
    sc: Vec<f64>,
    /// Visit order of the current round (indices into `children`): the active
    /// children in queue order.
    order: Vec<usize>,
    /// How far into `order` this round has been visited.
    round: usize,
}

struct RtSeq {
    root_id: String,
    heads: Vec<HeadInfo>,
    /// Mutable remaining hours per head (parallel to `heads`).
    head_rem: Vec<f64>,
    /// Index of the current head.
    head_idx: usize,
    priority: u8,
    deadlines: Vec<Deadline>,
    /// What each hard deadline of the sequence requires (spec 04 §Hard
    /// deadlines are guarantees).
    deadline_work: Vec<DeadlineWork>,
    /// The promise tag when the sequence is a promise's virtual sequence
    /// (spec 04 §Hard deadlines are guarantees). Boxed: the tag is only read
    /// for its reasons, and keeping it inline bloats every runtime node.
    hard_set: Option<Box<HardSeq>>,
    /// Mutable total remaining hours (used for urgency).
    remaining: f64,
    /// Mutable `p90` remaining hours (a hard deadline is weighed with these).
    remaining_p90: f64,
    served: f64,
    /// Bucket names from the top-level bucket down to this sequence.
    bucket_path: Vec<String>,
    /// The buckets of [`Self::bucket_path`], in the same order, as
    /// `(runtime node index, the weight the user set)`.
    ancestors: Vec<(usize, u32)>,
    /// Surplus assigned by the history formula at initialization.
    initial_surplus: f64,
    /// Served hours used for the "overlooked" explanation.
    initial_served: f64,
    /// Fair share used for the "overlooked" explanation.
    initial_fair: f64,
}

/// Mutable simulation state.
pub(crate) struct Sim<'a> {
    params: &'a StrategyParams,
    focus: &'a dyn FocusHours,
    nodes: Vec<RtNode>,
    root: usize,
    /// For every node, the bucket that holds it and the slot it occupies there
    /// (the root has none). This is the chain a packet charges; a packet the
    /// *Hard deadlines* super bucket serves walks it exactly like a packet of
    /// the sequence's own bucket would (spec 04 §Hard deadlines are
    /// guarantees).
    parents: Vec<Option<(usize, usize)>>,
    suggestions: Vec<Suggestion>,
    cumulative: f64,
}

/// The plan of `docs/spec/04`: the surplus round robin, with the *Hard
/// deadlines* super bucket served strictly first (spec 04 §Hard deadlines are
/// guarantees).
///
/// The super bucket is decided from the plan the round robin emits on its own:
/// that provisional plan says where the work of each hard deadline would
/// complete, which is what the promotion of [`deadlines::promotions`] compares
/// against `safety · A`. The soft-deadline check reads the final plan, because
/// serving the super bucket first pushes everything else later.
pub(crate) fn plan(
    root: &SchedNode,
    params: &StrategyParams,
    focus: &dyn FocusHours,
) -> Vec<Suggestion> {
    let mut provisional = Sim::new(root, params, focus);
    provisional.init_surplus();
    provisional.run();
    let plan = std::mem::take(&mut provisional.suggestions);
    let promotions = provisional.promotions(&plan);

    let mut suggestions = match promotions.is_empty() {
        true => plan,
        false => serve(root, params, focus, &promotions),
    };
    deadlines::flag_soft_at_risk(&mut suggestions);
    suggestions
}

/// Run the algorithm, serving `promotions` strictly before the tree.
fn serve(
    root: &SchedNode,
    params: &StrategyParams,
    focus: &dyn FocusHours,
    promotions: &[Promotion],
) -> Vec<Suggestion> {
    let mut sim = Sim::new(root, params, focus);
    sim.init_surplus();
    for promotion in promotions {
        sim.serve_super(promotion);
    }
    sim.run();
    sim.suggestions
}

impl<'a> Sim<'a> {
    fn new(root: &SchedNode, params: &'a StrategyParams, focus: &'a dyn FocusHours) -> Self {
        let mut nodes = Vec::new();
        let mut children = Vec::new();
        let root_input: &[SchedNode] = match root {
            SchedNode::Bucket { children, .. } => children,
            SchedNode::Sequence(_) => std::slice::from_ref(root),
        };
        for child in root_input {
            if let Some(idx) = build_node(child, &[], &[], &mut nodes) {
                children.push(idx);
            }
        }
        let sc = vec![0.0; children.len()];
        let root_idx = nodes.len();
        nodes.push(RtNode::Bucket(RtBucket {
            weight: 1,
            children,
            sc,
            order: Vec::new(),
            round: 0,
        }));

        let mut parents = vec![None; nodes.len()];
        for (index, node) in nodes.iter().enumerate() {
            if let RtNode::Bucket(bucket) = node {
                for (slot, &child) in bucket.children.iter().enumerate() {
                    parents[child] = Some((index, slot));
                }
            }
        }

        Self {
            params,
            focus,
            nodes,
            root: root_idx,
            parents,
            suggestions: Vec::new(),
            cumulative: 0.0,
        }
    }

    // ----- small accessors ------------------------------------------------

    /// Take visit steps of the root until the plan stops.
    ///
    /// The simulation normally stops on `max_suggestions`, on the horizon, or
    /// when nothing is active: a visit charges a positive quantum and every
    /// packet it credits back is positive, so the surplus counters always
    /// drain. A hand-edited `StrategyParams` (NaN quantum, …) can freeze that
    /// accounting and turn visits into no-ops; the step budget turns that
    /// livelock into a truncated suggestion list.
    fn run(&mut self) {
        let step_budget = (self.params.max_suggestions as u64)
            .saturating_mul(4096)
            .saturating_add(1_000_000);
        let root = self.root;
        for _ in 0..step_budget {
            if self.should_stop() || !self.node_active(root) {
                break;
            }
            self.visit(root);
        }
    }

    /// The runtime node of a sequence, by root id.
    fn node_of(&self, root_id: &str) -> Option<usize> {
        self.nodes.iter().position(|node| match node {
            RtNode::Seq(seq) => seq.root_id == root_id,
            RtNode::Bucket(_) => false,
        })
    }

    /// The *Hard deadlines* super bucket for a provisional plan (spec 04
    /// §Hard deadlines are guarantees): the hard-deadline sequences the
    /// provisional plan would miss, in the order they are served.
    ///
    /// Only the sequences the simulation built are candidates, so a killed
    /// bucket or an idle sequence stays out, exactly like it stays out of the
    /// plan.
    fn promotions(&self, provisional: &[Suggestion]) -> Vec<Promotion> {
        let candidates: Vec<deadlines::Candidate<'_>> = self
            .nodes
            .iter()
            .filter_map(|node| match node {
                RtNode::Seq(seq) => Some(deadlines::Candidate {
                    root_id: &seq.root_id,
                    deadline_work: &seq.deadline_work,
                }),
                RtNode::Bucket(_) => None,
            })
            .collect();
        deadlines::promotions(&candidates, provisional, self.focus, self.params)
    }

    /// Serve one promoted sequence strictly first: the packets of the work its
    /// deadline requires, in head order (spec 04 §Hard deadlines are
    /// guarantees).
    ///
    /// The sequence serves until the required hours are emitted — it is not
    /// drained: the rest of it stays in its own bucket and competes there. The
    /// work served is charged to that bucket's surplus counters, so the horizon
    /// stays fair over the whole plan.
    fn serve_super(&mut self, promotion: &Promotion) {
        let Some(node) = self.node_of(&promotion.root_id) else {
            return;
        };
        let mut emitted = 0.0;
        // A hand-edited `max_slice_hours` (NaN, say) would make every packet
        // negative-sized and the required hours unreachable: the budget turns
        // that livelock into a truncated super bucket.
        let mut budget = (self.params.max_suggestions as u64).saturating_add(1_000_000);
        while self.node_active(node)
            && !self.should_stop()
            && emitted < promotion.serves - EPS
            && budget > 0
        {
            let hours = self.emit_seq(node);
            if hours <= 0.0 {
                break;
            }
            self.charge_ancestors(node, hours);
            emitted += hours;
            budget -= 1;
        }
        if emitted > 0.0 {
            deadlines::push_reason(
                &mut self.suggestions,
                &promotion.root_id,
                promotion.reason(self.params),
            );
        }
    }

    /// Credit `hours` to the surplus counter of every bucket on the chain of
    /// `c`, exactly like the visit that emitted a packet of its own bucket
    /// would (spec 04 §Hard deadlines are guarantees).
    ///
    /// This is what keeps the horizon fair when the super bucket took the work
    /// early: the bucket that owns the ticket — and every bucket above it — has
    /// spent its share, so its siblings get theirs.
    fn charge_ancestors(&mut self, c: usize, hours: f64) {
        let mut current = c;
        while let Some((bucket, slot)) = self.parents[current] {
            self.set_sc(bucket, slot, self.get_sc(bucket, slot) + hours);
            current = bucket;
        }
    }

    fn child_count(&self, b: usize) -> usize {
        match &self.nodes[b] {
            RtNode::Bucket(bk) => bk.children.len(),
            RtNode::Seq(_) => 0,
        }
    }

    fn child(&self, b: usize, i: usize) -> usize {
        match &self.nodes[b] {
            RtNode::Bucket(bk) => bk.children[i],
            RtNode::Seq(_) => b,
        }
    }

    fn get_sc(&self, b: usize, i: usize) -> f64 {
        match &self.nodes[b] {
            RtNode::Bucket(bk) => bk.sc[i],
            RtNode::Seq(_) => 0.0,
        }
    }

    fn set_sc(&mut self, b: usize, i: usize, value: f64) {
        if let RtNode::Bucket(bk) = &mut self.nodes[b] {
            bk.sc[i] = value;
        }
    }

    fn is_seq(&self, c: usize) -> bool {
        matches!(self.nodes[c], RtNode::Seq(_))
    }

    // ----- activity & head bookkeeping -----------------------------------

    fn current_head(&self, c: usize) -> Option<usize> {
        match &self.nodes[c] {
            RtNode::Seq(s) => {
                if s.head_idx < s.head_rem.len() && s.head_rem[s.head_idx] > EPS {
                    Some(s.head_idx)
                } else {
                    None
                }
            }
            RtNode::Bucket(_) => None,
        }
    }

    fn node_active(&self, c: usize) -> bool {
        match &self.nodes[c] {
            RtNode::Seq(_) => self.current_head(c).is_some(),
            RtNode::Bucket(bk) => bk.children.iter().any(|&ch| self.node_active(ch)),
        }
    }

    fn advance_head(&mut self, c: usize) {
        if let RtNode::Seq(s) = &mut self.nodes[c] {
            let mut i = s.head_idx + 1;
            while i < s.head_rem.len() && s.head_rem[i] <= EPS {
                i += 1;
            }
            s.head_idx = i;
        }
    }

    // ----- weights --------------------------------------------------------

    fn seq_urgency(&self, c: usize) -> f64 {
        match &self.nodes[c] {
            RtNode::Seq(s) => weights::sequence_urgency(
                &s.deadlines,
                s.remaining,
                s.remaining_p90,
                self.focus,
                self.params,
            ),
            RtNode::Bucket(_) => 1.0,
        }
    }

    fn node_max_urgency(&self, c: usize) -> f64 {
        match &self.nodes[c] {
            RtNode::Seq(_) => self.seq_urgency(c),
            RtNode::Bucket(_) => self.bucket_max_urgency(c),
        }
    }

    fn bucket_max_urgency(&self, b: usize) -> f64 {
        let mut max_u = 0.0_f64;
        for i in 0..self.child_count(b) {
            let c = self.child(b, i);
            if self.node_active(c) {
                max_u = max_u.max(self.node_max_urgency(c));
            }
        }
        max_u
    }

    fn node_weight(&self, c: usize) -> f64 {
        match &self.nodes[c] {
            RtNode::Seq(s) => {
                let urgency = self.seq_urgency(c);
                let head_remaining = if s.head_idx < s.head_rem.len() {
                    s.head_rem[s.head_idx]
                } else {
                    0.0
                };
                weights::sequence_weight(s.priority, urgency, head_remaining, self.params)
            }
            RtNode::Bucket(bk) => {
                weights::bucket_weight(bk.weight, self.bucket_max_urgency(c), self.params)
            }
        }
    }

    fn active_children_weight_sum(&self, b: usize) -> f64 {
        let mut sum = 0.0_f64;
        for i in 0..self.child_count(b) {
            let c = self.child(b, i);
            if self.node_active(c) {
                sum += self.node_weight(c);
            }
        }
        sum
    }

    fn served_of(&self, c: usize) -> f64 {
        match &self.nodes[c] {
            RtNode::Seq(s) => s.served,
            RtNode::Bucket(_) => self.served_sum(c),
        }
    }

    fn served_sum(&self, b: usize) -> f64 {
        let mut sum = 0.0_f64;
        for i in 0..self.child_count(b) {
            sum += self.served_of(self.child(b, i));
        }
        sum
    }

    // ----- initial surplus from history ----------------------------------

    fn init_surplus(&mut self) {
        let cap = 3.0 * self.params.quantum_hours;
        let gamma = self.params.gamma;
        let buckets: Vec<usize> = (0..self.nodes.len())
            .filter(|&i| matches!(self.nodes[i], RtNode::Bucket(_)))
            .collect();
        for b in buckets {
            let total_served = self.served_sum(b);
            let sum_w = self.active_children_weight_sum(b);
            if sum_w <= 0.0 {
                continue;
            }
            let count = self.child_count(b);
            for i in 0..count {
                let c = self.child(b, i);
                if !self.node_active(c) {
                    self.set_sc(b, i, 0.0);
                    continue;
                }
                let w = self.node_weight(c);
                let served_c = self.served_of(c);
                let fair = total_served * w / sum_w;
                let sc = (gamma * (served_c - fair)).clamp(-cap, cap);
                self.set_sc(b, i, sc);
                if let RtNode::Seq(s) = &mut self.nodes[c] {
                    s.initial_served = served_c;
                    s.initial_fair = fair;
                    s.initial_surplus = sc;
                }
            }
        }
    }

    // ----- round robin ----------------------------------------------------

    fn should_stop(&self) -> bool {
        self.suggestions.len() >= self.params.max_suggestions
            || self.cumulative >= self.params.horizon_hours
    }

    /// Start a new round of bucket `b`: its active children in queue order
    /// (the input order of the tree, `position`, spec 04 §Inputs). Returns
    /// whether any child is left to visit.
    ///
    /// Weights do not reorder the round: they set the quantum each child is
    /// charged, and the initial surplus decides who is skipped.
    fn start_round(&mut self, b: usize) -> bool {
        let order: Vec<usize> = (0..self.child_count(b))
            .filter(|&position| self.node_active(self.child(b, position)))
            .collect();

        let active = !order.is_empty();
        if let RtNode::Bucket(bucket) = &mut self.nodes[b] {
            bucket.order = order;
            bucket.round = 0;
        }
        active
    }

    /// Return the index (into `b`'s children) of the child to visit next, and
    /// advance `b` past it: the next entry of the current round, starting a new
    /// round when the previous one is done. Children that became inactive
    /// during the round have left the rotation and are skipped.
    fn next_active_child(&mut self, b: usize) -> Option<usize> {
        loop {
            let (round, len) = match &self.nodes[b] {
                RtNode::Bucket(bucket) => (bucket.round, bucket.order.len()),
                RtNode::Seq(_) => return None,
            };
            if round >= len {
                if !self.start_round(b) {
                    return None;
                }
                continue;
            }
            let position = match &self.nodes[b] {
                RtNode::Bucket(bucket) => bucket.order[round],
                RtNode::Seq(_) => return None,
            };
            if let RtNode::Bucket(bucket) = &mut self.nodes[b] {
                bucket.round = round + 1;
            }
            let c = self.child(b, position);
            if self.node_active(c) {
                return Some(position);
            }
        }
    }

    /// One visit step of bucket `b`; returns the hours emitted during it.
    fn visit(&mut self, b: usize) -> f64 {
        let Some(ci) = self.next_active_child(b) else {
            return 0.0;
        };
        let c = self.child(b, ci);
        let sum_w = self.active_children_weight_sum(b);
        if sum_w <= 0.0 {
            return 0.0;
        }
        let quantum = self.params.quantum_hours * self.node_weight(c) / sum_w;
        self.set_sc(b, ci, self.get_sc(b, ci) - quantum);

        let mut emitted = 0.0_f64;
        while self.get_sc(b, ci) < 0.0 && self.node_active(c) && !self.should_stop() {
            let hours = self.emit(c);
            if hours <= 0.0 {
                break;
            }
            emitted += hours;
            self.set_sc(b, ci, self.get_sc(b, ci) + hours);
        }
        if !self.node_active(c) {
            self.set_sc(b, ci, 0.0);
        }
        emitted
    }

    /// Emit one packet from `c` (recursively for buckets) and return its hours.
    fn emit(&mut self, c: usize) -> f64 {
        if self.is_seq(c) {
            self.emit_seq(c)
        } else {
            self.visit(c)
        }
    }

    /// The reasons of a packet of a promise's virtual sequence (spec 04 §Hard
    /// deadlines are guarantees): an inherited head says which carrier it
    /// blocks, and a blocker that is not mine is named.
    fn hard_reasons(seq: &RtSeq, hi: usize, mut reasons: Vec<String>) -> Vec<String> {
        let Some(hard) = &seq.hard_set else {
            return reasons;
        };
        let issue_id = &seq.heads[hi].issue_id;
        if let Some((_, carrier)) = hard
            .inherited
            .iter()
            .find(|(inherited, _)| inherited == issue_id)
        {
            reasons.insert(
                0,
                format!(
                    "Hard deadline (blocks {carrier}, due {})",
                    hard.date.format("%a %d %b")
                ),
            );
        }
        for blocker in &hard.foreign_blockers {
            reasons.push(format!("Blocked by {blocker} (not mine)"));
        }
        reasons
    }

    fn emit_seq(&mut self, c: usize) -> f64 {
        let Some(hi) = self.current_head(c) else {
            return 0.0;
        };
        // `emit` routes sequences here only.
        let RtNode::Seq(seq) = &self.nodes[c] else {
            return 0.0;
        };
        let head_remaining = seq.head_rem[hi];
        let slice = head_remaining.min(self.params.max_slice_hours).max(0.0);
        if slice <= EPS {
            // Only a non-positive `max_slice_hours` (a hand-edited custom
            // parameter) can get here: consume the head so the simulation
            // terminates instead of visiting it forever.
            self.advance_head(c);
            return 0.0;
        }

        let remaining = seq.remaining;
        let urgency = self.seq_urgency(c);
        let weight = weights::sequence_weight(seq.priority, urgency, head_remaining, self.params);
        // The explanation panel of spec 08 shows what the numbers were when the
        // packet was emitted: the size factor, the weight of every bucket on
        // the path, and the deadline math.
        let size_factor = weights::size_factor(head_remaining, self.params.delta);
        let bucket_weights: Vec<BucketWeight> = seq
            .ancestors
            .iter()
            .map(|&(bucket, user_weight)| BucketWeight {
                user_weight,
                weight: self.node_weight(bucket),
            })
            .collect();
        let deadline_math: Vec<DeadlineMath> = seq
            .deadlines
            .iter()
            .map(|deadline| DeadlineMath {
                date: deadline.date,
                hard: deadline.hard,
                available_focus_hours: self.focus.available_focus_hours(deadline.date).max(0.0),
                remaining_hours: if deadline.hard {
                    seq.remaining_p90
                } else {
                    remaining
                },
            })
            .collect();
        let reasons = explain::build(&ReasonContext {
            params: self.params,
            focus: self.focus,
            priority: seq.priority,
            deadlines: &seq.deadlines,
            remaining,
            remaining_p90: seq.remaining_p90,
            head_remaining,
            served: seq.initial_served,
            fair: seq.initial_fair,
            initial_surplus: seq.initial_surplus,
        });
        let reasons = Self::hard_reasons(seq, hi, reasons);

        self.suggestions.push(Suggestion {
            rank: self.suggestions.len() + 1,
            issue_id: seq.heads[hi].issue_id.clone(),
            identifier: seq.heads[hi].identifier.clone(),
            title: seq.heads[hi].title.clone(),
            sequence_root_id: seq.root_id.clone(),
            bucket_path: seq.bucket_path.clone(),
            bucket_weights,
            slice_hours: slice,
            cumulative_hours: self.cumulative,
            weight,
            priority_factor: weights::priority_factor(seq.priority),
            urgency,
            size_factor,
            deadline_math,
            initial_surplus: seq.initial_surplus,
            reasons,
        });

        self.cumulative += slice;
        if let RtNode::Seq(s) = &mut self.nodes[c] {
            s.head_rem[hi] -= slice;
            s.remaining = (s.remaining - slice).max(0.0);
            s.remaining_p90 = (s.remaining_p90 - slice).max(0.0);
        }
        if matches!(&self.nodes[c], RtNode::Seq(s) if s.head_rem[hi] <= EPS) {
            self.advance_head(c);
        }
        slice
    }
}

/// Recursively build the runtime mirror of a [`SchedNode`], dropping killed
/// buckets (weight `0`) and sequences that cannot emit anything.
///
/// `parent_path` and `ancestors` describe where the node sits in the tree: the
/// bucket names and `(node index, user weight)` pairs from the top-level bucket
/// down. A bucket whose whole subtree is dropped stays in `nodes` as an inactive
/// bucket; it is never visited, never emits and never appears in a bucket path.
fn build_node(
    node: &SchedNode,
    parent_path: &[String],
    ancestors: &[(usize, u32)],
    nodes: &mut Vec<RtNode>,
) -> Option<usize> {
    match node {
        SchedNode::Bucket {
            name,
            weight,
            children,
            ..
        } => {
            if *weight == 0 {
                return None;
            }
            let mut path = parent_path.to_vec();
            path.push(name.clone());

            let index = nodes.len();
            nodes.push(RtNode::Bucket(RtBucket {
                weight: *weight,
                children: Vec::new(),
                sc: Vec::new(),
                order: Vec::new(),
                round: 0,
            }));

            let mut chain = ancestors.to_vec();
            chain.push((index, *weight));
            let mut idxs = Vec::new();
            for child in children {
                if let Some(idx) = build_node(child, &path, &chain, nodes) {
                    idxs.push(idx);
                }
            }

            let sc = vec![0.0; idxs.len()];
            if let RtNode::Bucket(bucket) = &mut nodes[index] {
                bucket.children = idxs;
                bucket.sc = sc;
            }
            Some(index)
        }
        SchedNode::Sequence(info) => {
            if info.heads.is_empty() {
                return None;
            }
            let head_rem: Vec<f64> = info.heads.iter().map(|h| h.remaining_hours).collect();
            let mut head_idx = 0;
            while head_idx < head_rem.len() && head_rem[head_idx] <= EPS {
                head_idx += 1;
            }
            if head_idx >= head_rem.len() {
                return None;
            }
            nodes.push(RtNode::Seq(RtSeq {
                root_id: info.root_id.clone(),
                heads: info.heads.clone(),
                head_rem,
                head_idx,
                priority: info.priority,
                deadlines: info.deadlines.clone(),
                deadline_work: info.deadline_work.clone(),
                hard_set: info.hard_set.clone().map(Box::new),
                remaining: info.remaining_hours,
                remaining_p90: info.remaining_hours_p90,
                served: info.served_hours_decayed,
                bucket_path: parent_path.to_vec(),
                ancestors: ancestors.to_vec(),
                initial_surplus: 0.0,
                initial_served: 0.0,
                initial_fair: 0.0,
            }));
            Some(nodes.len() - 1)
        }
    }
}
