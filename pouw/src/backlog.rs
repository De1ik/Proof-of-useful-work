use sawtooth_sdk::consensus::engine::{Block, BlockId};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashSet;

#[derive(Serialize, Deserialize, Debug)]
pub struct Dag {
    pub data: String,
    pub links: Vec<Link>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Link {
    pub Name: String,
    pub Size: u64,
    pub Cid: Cid,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Cid {
    #[serde(rename = "/")]
    pub cid: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct IpfsResponse {
    pub Name: String,
    pub Hash: String,
    pub Size: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Solution {
    pub solution: String,
    pub problem: String,
    pub hyperparams: String,
    pub metric: f64,
    #[serde(default)]
    pub objective: String,
    #[serde(default)]
    pub node_slot: usize,
    pub valid: bool,
    pub valid_solutions: Vec<String>,
    pub invalid_problems: Vec<String>,
}

impl Solution {
    pub fn satisfies_problem_threshold(&self, problem_cid: &str) -> bool {
        self.valid
            && !self
                .invalid_problems
                .iter()
                .any(|problem| problem == problem_cid)
    }
}

pub enum BlockValidity {
    VALID,
    INVALID,
    ERROR,
}

#[derive(Debug)]
pub struct Backlog {
    items: Vec<(Block, Option<Solution>)>,
}

impl Backlog {
    pub fn new() -> Self {
        Backlog { items: Vec::new() }
    }

    pub fn insert(&mut self, block: &Block, solution: Option<Solution>) {
        self.items.push((block.clone(), solution));

        self.items.sort_by(
            |a: &(Block, Option<Solution>), b: &(Block, Option<Solution>)| match (&a.1, &b.1) {
                (Some(sol_a), Some(sol_b)) => {
                    let invalid_len_a = sol_a.invalid_problems.len();
                    let invalid_len_b = sol_b.invalid_problems.len();
                    invalid_len_a
                        .cmp(&invalid_len_b)
                        .then_with(|| sol_b.valid.cmp(&sol_a.valid))
                        .then_with(|| {
                            if sol_a.objective == "min" || sol_b.objective == "min" {
                                sol_a
                                    .metric
                                    .partial_cmp(&sol_b.metric)
                                    .unwrap_or(Ordering::Equal)
                            } else {
                                sol_b
                                    .metric
                                    .partial_cmp(&sol_a.metric)
                                    .unwrap_or(Ordering::Equal)
                            }
                        })
                        .then_with(|| a.0.block_id.cmp(&b.0.block_id))
                }
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => a.0.block_id.cmp(&b.0.block_id),
            },
        );
    }

    pub fn get_first(&self) -> Option<&(Block, Option<Solution>)> {
        self.items.first()
    }

    pub fn find_by_block_id(&self, block_id: &BlockId) -> Option<&(Block, Option<Solution>)> {
        self.items
            .iter()
            .find(|(block, _)| block.block_id == *block_id)
    }

    pub fn find_by_problem_cid(&self, problem_cid: &str) -> Vec<String> {
        self.items
            .iter()
            .filter_map(|(_, solution)| {
                solution.as_ref().and_then(|sol| {
                    if sol.problem == problem_cid {
                        Some(sol.solution.clone())
                    } else {
                        None
                    }
                })
            })
            .collect()
    }

    pub fn candidate_count(&self, problem_cid: &str) -> usize {
        self.items
            .iter()
            .filter_map(|(_, solution)| solution.as_ref())
            .filter(|solution| solution.problem == problem_cid)
            .map(|solution| solution.node_slot)
            .collect::<HashSet<_>>()
            .len()
    }

    pub fn validated_candidate_count(
        &self,
        problem_cid: &str,
        validated_block_ids: &HashSet<BlockId>,
    ) -> usize {
        self.items
            .iter()
            .filter(|(block, _)| validated_block_ids.contains(&block.block_id))
            .filter_map(|(_, solution)| solution.as_ref())
            .filter(|solution| solution.problem == problem_cid)
            .map(|solution| solution.node_slot)
            .collect::<HashSet<_>>()
            .len()
    }

    pub fn get_best_for_problem(&self, problem_cid: &str) -> Option<&(Block, Option<Solution>)> {
        self.items.iter().find(|(_, solution)| {
            solution
                .as_ref()
                .map(|solution| solution.problem == problem_cid)
                .unwrap_or(false)
        })
    }

    pub fn get_best_validated_for_problem(
        &self,
        problem_cid: &str,
        validated_block_ids: &HashSet<BlockId>,
    ) -> Option<&(Block, Option<Solution>)> {
        self.items.iter().find(|(block, solution)| {
            validated_block_ids.contains(&block.block_id)
                && solution
                    .as_ref()
                    .map(|solution| solution.problem == problem_cid)
                    .unwrap_or(false)
        })
    }

    pub fn get_first_validated(
        &self,
        validated_block_ids: &HashSet<BlockId>,
    ) -> Option<&(Block, Option<Solution>)> {
        self.items
            .iter()
            .find(|(block, _)| validated_block_ids.contains(&block.block_id))
    }

    pub fn remove_by_block_id(&mut self, block_id: &BlockId) -> bool {
        let initial_len = self.items.len();
        self.items.retain(|(block, _)| block.block_id != *block_id);
        initial_len != self.items.len()
    }

    pub fn remove_by_problem_cid(&mut self, problem_cid: &str) -> bool {
        let initial_len = self.items.len();
        self.items.retain(|(_, solution)| match solution {
            Some(sol) => sol.problem != problem_cid,
            None => true,
        });
        initial_len != self.items.len()
    }

    pub fn remove_all(&mut self) {
        self.items.clear()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(block_id: u8, slot: usize, metric: f64, objective: &str) -> (Block, Solution) {
        (
            Block {
                block_id: vec![block_id],
                ..Block::default()
            },
            Solution {
                solution: format!("solution-{}", slot),
                problem: "problem".to_owned(),
                hyperparams: format!("[{}]", slot),
                metric,
                objective: objective.to_owned(),
                node_slot: slot,
                valid: true,
                valid_solutions: vec![],
                invalid_problems: vec![],
            },
        )
    }

    #[test]
    fn selects_highest_max_metric() {
        let mut backlog = Backlog::new();
        for (block, solution) in [
            candidate(1, 0, 0.75, "max"),
            candidate(2, 1, 1.0, "max"),
            candidate(3, 2, 0.9, "max"),
        ] {
            backlog.insert(&block, Some(solution));
        }

        let (_, solution) = backlog.get_best_for_problem("problem").unwrap();
        assert_eq!(solution.as_ref().unwrap().node_slot, 1);
        assert_eq!(backlog.candidate_count("problem"), 3);
    }

    #[test]
    fn selects_lowest_min_metric() {
        let mut backlog = Backlog::new();
        for (block, solution) in [
            candidate(1, 0, 0.071, "min"),
            candidate(2, 1, 0.013, "min"),
            candidate(3, 2, 0.002, "min"),
        ] {
            backlog.insert(&block, Some(solution));
        }

        let (_, solution) = backlog.get_best_for_problem("problem").unwrap();
        assert_eq!(solution.as_ref().unwrap().node_slot, 2);
    }

    #[test]
    fn metric_ties_use_block_id() {
        let mut backlog = Backlog::new();
        for (block, solution) in [
            candidate(3, 0, 1.0, "max"),
            candidate(1, 1, 1.0, "max"),
            candidate(2, 2, 1.0, "max"),
        ] {
            backlog.insert(&block, Some(solution));
        }

        let (block, _) = backlog.get_best_for_problem("problem").unwrap();
        assert_eq!(block.block_id, vec![1]);
    }

    #[test]
    fn previous_invalid_problem_does_not_disqualify_current_solution() {
        let (_, solution) = candidate(1, 0, 0.9, "max");
        let solution = Solution {
            invalid_problems: vec!["old-problem".to_owned()],
            ..solution
        };

        assert!(solution.satisfies_problem_threshold("problem"));
        assert!(!solution.satisfies_problem_threshold("old-problem"));
    }
}
