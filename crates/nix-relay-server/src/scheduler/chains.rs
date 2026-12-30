use std::{
    collections::{BTreeSet, HashSet},
    time::Duration,
};

use nix_relay_protocol::{DrvPath, Priority};

use super::{Node, NodeState, Scheduler};

type Queue = BTreeSet<(Duration, DrvPath)>;

impl Scheduler {
    pub(super) fn extend_chains(&mut self, changed: &[DrvPath]) {
        let order = self.dependents_first(changed);
        let mut upcoming: HashSet<DrvPath> = order.iter().cloned().collect();
        let mut queue = Queue::new();
        for drv in order {
            upcoming.remove(&drv);
            self.extend_inputs(&drv, &mut upcoming, &mut queue);
        }
        while let Some((_, drv)) = queue.pop_first() {
            upcoming.remove(&drv);
            self.extend_inputs(&drv, &mut upcoming, &mut queue);
        }
    }

    fn extend_inputs(&mut self, drv: &str, upcoming: &mut HashSet<DrvPath>, queue: &mut Queue) {
        let Some(node) = self.nodes.get(drv) else {
            return;
        };
        let (priority, chain) = (node.priority, node.chain);
        let inputs: Vec<DrvPath> = node.pending.keys().cloned().collect();
        for input in inputs {
            if let Some(before) = self.raise(&input, priority, chain)
                && upcoming.insert(input.clone())
            {
                queue.insert((before, input));
            }
        }
    }

    pub(super) fn raise(
        &mut self,
        drv: &str,
        priority: Priority,
        behind: Duration,
    ) -> Option<Duration> {
        let node = self.nodes.get_mut(drv)?;
        let before = node.chain;
        let chain = before.max(node.estimate.time.saturating_add(behind));
        let priority = node.priority.max(priority);
        if (priority, chain) == (node.priority, before) {
            return None;
        }
        let waiting = self.ready.remove(&node.urgency());
        node.priority = priority;
        node.chain = chain;
        if waiting {
            self.ready.insert(node.urgency());
        }
        Some(before)
    }

    pub(super) fn rank_again(&mut self) {
        let builds = &self.builds;
        let all: Vec<DrvPath> = self
            .nodes
            .iter_mut()
            .map(|(drv, node)| {
                node.chain = node.estimate.time;
                node.priority = node
                    .builds
                    .iter()
                    .filter_map(|build| builds.get(build))
                    .map(|build| build.priority)
                    .max()
                    .unwrap_or(Priority::Background);
                drv.clone()
            })
            .collect();
        self.ready.clear();
        self.extend_chains(&all);
        self.ready = self
            .nodes
            .values()
            .filter(|node| node.state == NodeState::Ready)
            .map(Node::urgency)
            .collect();
    }

    fn dependents_first(&self, changed: &[DrvPath]) -> Vec<DrvPath> {
        let changed: HashSet<&DrvPath> = changed.iter().collect();
        let mut stack: Vec<(&DrvPath, bool)> = changed.iter().map(|&drv| (drv, false)).collect();
        let mut seen = HashSet::new();
        let mut order = Vec::new();
        while let Some((drv, inputs_done)) = stack.pop() {
            if inputs_done {
                order.push(drv.clone());
            } else if seen.insert(drv) {
                stack.push((drv, true));
                if let Some(node) = self.nodes.get(drv) {
                    stack.extend(
                        node.pending
                            .keys()
                            .filter(|input| changed.contains(input))
                            .map(|input| (input, false)),
                    );
                }
            }
        }
        order.reverse();
        order
    }
}

#[cfg(test)]
mod tests;
