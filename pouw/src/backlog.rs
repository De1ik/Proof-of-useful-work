use sawtooth_sdk::consensus::engine::{Block, BlockId};
use serde::{Serialize, Deserialize};
use std::cmp::Ordering;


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
    pub Size: String
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Solution {
    pub solution: String,
    pub problem: String,
    pub hyperparams: String,
    pub metric: f64,
    pub valid: bool,
    pub valid_solutions: Vec<String>,
    pub invalid_problems: Vec<String>
}

pub enum BlockValidity {
    VALID,
    INVALID,
    ERROR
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
        
        self.items.sort_by(|a: &(Block, Option<Solution>), b: &(Block, Option<Solution>)| {
            match (&a.1, &b.1) {
                (Some(sol_a), Some(sol_b)) => {
                    let invalid_len_a = sol_a.invalid_problems.len();
                    let invalid_len_b = sol_b.invalid_problems.len();
                    if invalid_len_a == invalid_len_b {
                        // Sort by metric, higher metrics first; reverse the order by switching b and a
                        sol_b.metric.partial_cmp(&sol_a.metric).unwrap_or(Ordering::Equal)
                    } else {
                        invalid_len_a.cmp(&invalid_len_b) // Fewer invalid problems first
                    }
                },
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        });
    }

    pub fn get_first(&self) -> Option<&(Block, Option<Solution>)> {
        self.items.first()
    }

    pub fn find_by_block_id(&self, block_id: &BlockId) -> Option<&(Block, Option<Solution>)> {
        self.items.iter().find(|(block, _)| block.block_id == *block_id)
    }

    pub fn find_by_problem_cid(&self, problem_cid: &str) -> Vec<String> {
        self.items.iter()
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

    pub fn remove_by_block_id(&mut self, block_id: &BlockId) -> bool {
        let initial_len = self.items.len();
        self.items.retain(|(block, _)| block.block_id != *block_id);
        initial_len != self.items.len()
    }

    pub fn remove_by_problem_cid(&mut self, problem_cid: &str) -> bool {
        let initial_len = self.items.len();
        self.items.retain(|(_, solution)| {
            match solution {
                Some(sol) => sol.problem != problem_cid,
                None => true,
            }
        });
        initial_len != self.items.len() 
    }    

    pub fn remove_all(&mut self) {
        self.items.clear()
    }

}
