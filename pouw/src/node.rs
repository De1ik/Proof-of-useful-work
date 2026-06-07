//! The core PoUW algorithm
use crate::backlog::*;
use crate::config::PoUWConfig;
use crate::error::PouwError;
use futures_util::stream::StreamExt;
use itertools::Itertools;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use regex::Regex;
use reqwest::{Client, StatusCode};
use sawtooth_sdk::consensus::engine::{Block, BlockId, Error as SawError, Update};
use sawtooth_sdk::consensus::service::Service;
use serde_json::{json, Value};
use shiplift::{Container, ContainerOptions, Docker, Image, TagOptions};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{Cursor, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;
use std::{env, fs, io, vec};
use tar::Archive;
use tokio::fs::{remove_file, File};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub struct PouwNode {
    pub validator: Box<dyn Service>,
    pub receiver: Receiver<Update>,
    pub valid_blocks: Backlog,
    pub all_invalid_problems: HashSet<String>,
    pub block_initialized: bool,
    pub chain_head: Block,
    pub rest_api: String,
    pub ipfs_api: String,
    pub state_address: String,
    pub docker: Docker,
    pub update_recv_timeout: Duration,
    pub timer_inerval: Duration,
    pub retry_attempts: u32,
    pub pow_difficulty: usize,
    pub node_slot: usize,
    pub expected_candidates: usize,
    pub commit_requested: bool,
    pub validated_block_ids: HashSet<BlockId>,
    pub awaiting_commit: bool,
}

impl PouwNode {
    pub fn new(
        config: &PoUWConfig,
        chain_head: Block,
        validator: Box<dyn Service>,
        receiver: Receiver<Update>,
    ) -> Self {
        let node_slot = env::var("NODE_SLOT")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);

        let mut node = PouwNode {
            validator,
            receiver,
            valid_blocks: Backlog::new(),
            all_invalid_problems: HashSet::new(),
            block_initialized: false,
            chain_head: chain_head.clone(),
            rest_api: env::var("REST_API").unwrap_or_else(|_| "tcp://localhost:8008".to_string()),
            ipfs_api: env::var("IPFS_API").unwrap_or_else(|_| "http://172.17.0.1:5001".to_string()),
            state_address: "d67c9d17210ceeca6ba91e8fbe0393e071f3b6ec5446b43a2dcf4de87f4ba2184e0022"
                .to_string(),
            docker: Docker::new(),
            update_recv_timeout: config.update_recv_timeout,
            timer_inerval: config.timer_interval,
            retry_attempts: config.retry_attempts,
            pow_difficulty: config.pow_difficulty,
            node_slot,
            expected_candidates: config.expected_candidates.max(1),
            commit_requested: false,
            validated_block_ids: HashSet::new(),
            awaiting_commit: false,
        };

        info!(
            "PouwNode.new: New node created with slot {} and {} expected candidate(s).",
            node.node_slot, node.expected_candidates
        );
        node.valid_blocks.insert(&chain_head, None);
        info!("PouwNode.new: Chain head added to valid blocks log.");
        node
    }

    pub async fn handle_updates(&mut self, interrupt: &Arc<AtomicBool>) -> Result<(), PouwError> {
        loop {
            if interrupt.load(Ordering::Relaxed) {
                return Err(PouwError::TimerInterrupt("".to_owned()));
            }

            let incoming_message = self.receiver.recv_timeout(self.update_recv_timeout);

            match incoming_message {
                Ok(Update::BlockNew(block)) => {
                    debug!("PouwNode.handle_updates: BlockNew.");
                    let mut attempts = 0;
                    loop {
                        match self.on_block_new(&block).await {
                            Ok(()) => {
                                break;
                            }
                            Err(PouwError::InternalError(_)) if attempts < self.retry_attempts => {
                                attempts += 1;
                                info!(
                                    "BlockNew: Internal error, retrying... Attempt: {}",
                                    attempts
                                );
                                continue;
                            }
                            Err(PouwError::InternalError(_)) => {
                                error!("BlockNew: Internal error, maximum retries reached, stopping retries.");
                                return Ok(());
                            }
                            Err(PouwError::ServiceError(_, _))
                                if attempts < self.retry_attempts =>
                            {
                                attempts += 1;
                                info!("BlockNew: Service error, retrying... Attempt: {}", attempts);
                                continue;
                            }
                            Err(PouwError::ServiceError(_, _)) => {
                                error!("BlockNew: Service error, maximum retries reached, stopping retries.");
                                return Ok(());
                            }
                            Err(_) => {
                                error!("BlockNew: Unexpected error, stopping retries.");
                                return Ok(());
                            }
                        }
                    }
                }
                Ok(Update::BlockValid(block_id)) => {
                    debug!("PouwNode.handle_updates: BlockValid.");
                    let mut attempts = 0;
                    loop {
                        match self.on_block_valid(&block_id).await {
                            Ok(()) => {
                                break;
                            }
                            Err(PouwError::InternalError(_)) => {
                                error!("BlockValid: Internal error, stopping retries.");
                                return Ok(());
                            }
                            Err(PouwError::ServiceError(_, _))
                                if attempts < self.retry_attempts =>
                            {
                                attempts += 1;
                                info!(
                                    "BlockValid: Service error, retrying... Attempt: {}",
                                    attempts
                                );
                                continue;
                            }
                            Err(PouwError::ServiceError(_, _)) => {
                                error!("BlockValid: Service error, maximum retries reached, stopping retries.");
                                return Ok(());
                            }
                            Err(PouwError::InvalidPouw(e)) => {
                                error!("BlockValid: Block has invalid consensus: {}", e);
                                let _ = self.on_block_invalid(block_id).await;
                                return Ok(());
                            }
                            Err(_) => {
                                error!("BlockValid: Unexpected error...");
                                return Ok(());
                            }
                        }
                    }
                }
                Ok(Update::BlockInvalid(block_id)) => {
                    debug!("PouwNode.handle_updates: BlockInvalid.");
                    let _ = self.on_block_invalid(block_id).await;
                    return Ok(());
                }
                Ok(Update::BlockCommit(block_id)) => {
                    debug!("PouwNode.handle_updates: BlockCommit.");
                    return Err(PouwError::CommitingBlock(block_id));
                }
                Ok(Update::PeerMessage(message, _)) => {
                    debug!(
                        "PouwNode.handle_updates: Received PeerMessage message: {:?}",
                        message
                    );
                    return Ok(());
                }
                Ok(Update::Shutdown) => {
                    debug!("PouwNode.handle_updates: Received shutdown; stopping PoUW.");
                    return Err(PouwError::ShutDown());
                }
                Ok(Update::PeerConnected(info)) => {
                    debug!("PouwNode.handle_updates: Received PeerConnected message with peer info: {:?}", info);
                    return Ok(());
                }
                Ok(Update::PeerDisconnected(id)) => {
                    debug!(
                        "PouwNode.handle_updates: Received PeerDisconnected for peer ID: {:?}",
                        id
                    );
                    return Ok(());
                }
                Err(RecvTimeoutError::Timeout) => {
                    trace!("PouwNode.handle_updates: Timeout.");
                    return Ok(());
                }
                Err(RecvTimeoutError::Disconnected) => {
                    debug!("PouwNode.handle_updates: Disconnected from validator; stopping PoUW.");
                    return Err(PouwError::ShutDown());
                }
            }
        }
    }

    // Handle a 'BlockValid' update message from the validator
    // The block has been verified as valid, it is dropped from the valid blocks log and commited
    pub async fn on_block_valid(&mut self, block_id: &BlockId) -> Result<(), PouwError> {
        debug!(
            "PouwNode.on_block_valid: Got BlockValid: {}",
            hex::encode(&block_id)
        );

        // If the block is not valid return error, otherwise ignore
        if !self.valid_blocks.find_by_block_id(&block_id).is_some() {
            return Err(PouwError::InvalidPouw(format!(
                "PouwNode.on_block_valid: Block is not found in valid blocks: {}",
                hex::encode(&block_id)
            )));
        }
        self.validated_block_ids.insert(block_id.clone());

        let problem_cid = self
            .valid_blocks
            .find_by_block_id(block_id)
            .and_then(|(_, solution)| solution.as_ref())
            .map(|solution| solution.problem.clone())
            .ok_or_else(|| {
                PouwError::InternalError(format!(
                    "PouwNode.on_block_valid: Block has no solution payload: {}",
                    hex::encode(block_id)
                ))
            })?;

        let candidate_count = self
            .valid_blocks
            .validated_candidate_count(&problem_cid, &self.validated_block_ids);
        info!(
            "PouwNode.on_block_valid: Collected {}/{} candidate(s) for problem {}.",
            candidate_count, self.expected_candidates, problem_cid
        );

        let (winner_id, winner_slot, winner_metric, winner_hyperparams, winner_valid) = {
            let (block, solution) = self
                .valid_blocks
                .get_best_validated_for_problem(&problem_cid, &self.validated_block_ids)
                .ok_or_else(|| {
                    PouwError::InternalError(format!(
                        "PouwNode.on_block_valid: No candidate found for problem {}",
                        problem_cid
                    ))
                })?;
            let solution = solution.as_ref().ok_or_else(|| {
                PouwError::InternalError(
                    "PouwNode.on_block_valid: Winner has no solution.".to_owned(),
                )
            })?;
            (
                block.block_id.clone(),
                solution.node_slot,
                solution.metric,
                solution.hyperparams.clone(),
                solution.satisfies_problem_threshold(&problem_cid),
            )
        };

        if !winner_valid {
            info!("PouwNode.on_block_valid: No validated candidate currently satisfies the task threshold.");
            return Ok(());
        }

        info!(
            "PouwNode.on_block_valid: First threshold-satisfying candidate slot={} hyperparams={} metric={} block={}.",
            winner_slot,
            winner_hyperparams,
            winner_metric,
            hex::encode(&winner_id)
        );
        self.request_commit(winner_id)?;

        Ok(())
    }

    pub fn request_commit(&mut self, block_id: BlockId) -> Result<(), PouwError> {
        if self.commit_requested {
            return Ok(());
        }
        if self.block_initialized {
            match self.validator.cancel_block() {
                Ok(()) => {
                    self.block_initialized = false;
                    info!("PouwNode.request_commit: Cancelled the current publisher block before commit.");
                }
                Err(err) => {
                    debug!(
                        "PouwNode.request_commit: No publisher block to cancel: {:?}",
                        err
                    );
                    self.block_initialized = false;
                }
            }
        }
        self.commit_requested = true;
        self.awaiting_commit = true;
        self.validator.commit_block(block_id).map_err(|err| {
            self.commit_requested = false;
            self.awaiting_commit = false;
            error!("PouwNode.request_commit: Couldn't commit block: {:?}", err);
            PouwError::ServiceError(
                "PouwNode.request_commit: Failed to commit block.".into(),
                err,
            )
        })
    }

    // Handle a 'BlockInvalid' update message from the validator
    // The block is invalid, it is dropped from the valid blocks log and failed
    pub async fn on_block_invalid(&mut self, block_id: BlockId) -> Result<(), PouwError> {
        debug!(
            "PouwNode.on_block_invalid: Got BlockInvalid: {}",
            hex::encode(&block_id)
        );
        self.validated_block_ids.remove(&block_id);

        // drop block from the valid blocks log
        if self.valid_blocks.remove_by_block_id(&block_id) {
            info!("PouwNode.on_block_invalid: Block removed from valid blocks log.")
        } else {
            error!(
                "PouwNode.on_block_invalid: Received BlockInvalid for an unknown block: {}",
                hex::encode(&block_id)
            );
        };

        // Fail the block
        self.validator.fail_block(block_id).unwrap_or_else(|err| {
            error!(
                "PouwNode.on_block_invalid: Couldn't fail block due to error: {:?}",
                err
            )
        });

        Ok(())
    }

    // Handle a 'BlockCommit' update message from the validator
    // A block was sucessfully committed; update chain head and enable initialization.
    pub async fn on_block_commit(&mut self, block_id: BlockId) -> Result<(), PouwError> {
        info!(
            "PouwNode.on_block_commit: Got BlockCommit: {}",
            hex::encode(&block_id)
        );

        let block_payload = self.get_block_payload(&block_id)?;

        // the invalid problems claimed by block publisher added to all invalid problems
        for problem in block_payload.invalid_problems.clone() {
            if problem != "PoW" {
                self.all_invalid_problems.insert(problem.to_string());
            }
        }
        if block_payload.problem != "PoW" {
            self.all_invalid_problems
                .insert(block_payload.problem.clone());
        }

        // remove all valid block that solved commited problem solution
        self.valid_blocks.remove_all();
        self.validated_block_ids.clear();
        self.commit_requested = false;
        self.awaiting_commit = false;

        // update chain head
        let current_chain_head = self.validator.get_chain_head().map_err(|err| {
            PouwError::ServiceError(
                "PouwNode.on_block_commit: Failed to get chain head.".to_string(),
                err,
            )
        })?;
        self.chain_head = current_chain_head;

        // enable initialization of new block
        self.block_initialized = false;

        Ok(())
    }

    fn get_block_payload(&mut self, block_id: &BlockId) -> Result<Solution, PouwError> {
        let block = match self.validator.get_blocks(vec![block_id.clone()]) {
            Ok(block_map) => match block_map.get(block_id) {
                Some(block) => block.clone(),
                None => {
                    return Err(PouwError::InternalError(
                        "PouwNode.get_block_payload: No block available with provided id."
                            .to_string(),
                    ))
                }
            },
            Err(e) => {
                let message = format!(
                    "PouwNode.get_block_payload: Validator failed to get block: {}",
                    e
                );
                return Err(PouwError::ServiceError(message, e));
            }
        };

        let block_payload: Solution = match serde_json::from_slice(&block.payload) {
            Ok(block_payload) => {
                trace!(
                    "PouwNode.get_block_payload: Block payload: {:?}",
                    block_payload
                );
                block_payload
            }
            Err(e) => {
                let message = format!("PouwNode.get_block_payload: Block payload invalid: {}", e);
                return Err(PouwError::InternalError(message));
            }
        };

        Ok(block_payload)
    }

    pub async fn try_commit(&self, _attempt: &u32) -> Result<BlockId, PouwError> {
        debug!("PouwNode.try_commit: Trying to commit the best solution...");

        let problem_cid = match self.get_problems(&vec![]).await {
            Ok(problems_dag) => match self.select_problem(problems_dag).await {
                Ok(problem_cid) => problem_cid,
                Err(e) => {
                    error!(
                        "PouwNode.try_commit: Could not select current problem: {}",
                        e
                    );
                    return Err(e);
                }
            },
            Err(PouwError::InternalError(e)) => return Err(PouwError::InternalError(e)),
            Err(PouwError::NoProblemsAvailable(_)) => "".to_owned(),
            Err(e) => return Err(e),
        };

        info!("PouwNode.try_commit: Current problem: {}", problem_cid);

        let best_candidate = if problem_cid.is_empty() {
            self.valid_blocks
                .get_first_validated(&self.validated_block_ids)
        } else {
            self.valid_blocks
                .get_best_validated_for_problem(&problem_cid, &self.validated_block_ids)
        };

        match best_candidate {
            Some((block, Some(solution))) => {
                if problem_cid == "" {
                    return Ok(block.block_id.clone());
                }
                if solution.satisfies_problem_threshold(&problem_cid) {
                    return Ok(block.block_id.clone());
                } else {
                    return Err(PouwError::InvalidProblem(problem_cid));
                }
            }
            Some((_block, None)) => {
                error!("PouwNode.try_commit: Found a valid block with no solution.");
                return Err(PouwError::InvalidProblem(problem_cid));
            }
            None => {
                info!("PouwNode.try_commit: No blocks are available.");
                return Err(PouwError::InvalidProblem(problem_cid));
            }
        }
    }

    // Handle a 'BlockNew' update message from the validator
    // A new block has been sent by the validator, it must be checked.
    pub async fn on_block_new(&mut self, block: &Block) -> Result<(), PouwError> {
        debug!(
            "PouwNode.on_block_new: Got BlockNew: {} / {}",
            block.block_num,
            hex::encode(&block.block_id)
        );
        info!(
            "PouwNode.on_block_new: Previous block: {}",
            hex::encode(&block.previous_id)
        );
        info!(
            "PouwNode.on_block_new: Current chain head: {}",
            hex::encode(&self.chain_head.block_id)
        );

        // Have the validator check the block
        self.validator
            .check_blocks(vec![block.block_id.to_owned()])
            .map_err(|err| {
                PouwError::ServiceError(
                    format!(
                        "PouwNode.on_block_new: Validator failed to check block {:?} / {:?}",
                        block.block_num,
                        hex::encode(&block.block_id),
                    ),
                    err,
                )
            })?;

        // Check the previous block
        match self
            .validator
            .get_blocks(vec![block.previous_id.to_owned()])
        {
            Ok(block_map) => {
                if let Some(previous_block) = block_map.get(&block.previous_id.to_owned()) {
                    if previous_block.block_num != block.block_num - 1 {
                        return Err(PouwError::InvalidPouw(format!(
                            "PouwNode.on_block_new: Received block {:?} / {:?}, but its previous block ({:?} / {:?}) does not have the previous block_num.",
                            block.block_num, hex::encode(&block.block_id), block.block_num - 1, hex::encode(&block.previous_id),
                        )));
                    }
                } else {
                    return Err(PouwError::InvalidPouw(format!(
                        "PouwNode.on_block_new: Received orphaned block."
                    )));
                }
            }
            Err(e) => {
                let message =
                    format!("PouwNode.on_block_new: Validator failed to get previous block.");
                return Err(PouwError::ServiceError(message, e));
            }
        };

        // Blocks produced by competing validators can arrive from a fork that does
        // not currently match this node's local chain head. They still need to be
        // validated so a threshold-satisfying winner can be committed network-wide.
        if block.previous_id != self.chain_head.block_id {
            info!(
                "PouwNode.on_block_new: Validating fork candidate {:?} / {:?}; previous block ({:?} / {:?}) does not match local chain head.",
                block.block_num, hex::encode(&block.block_id), block.block_num - 1, hex::encode(&block.previous_id),
            );
        }

        // Check that the block's proof of useful work is valid
        match self.validate_pouw(&block).await {
            BlockValidity::ERROR => {
                return Err(PouwError::InternalError(format!(
                    "PouwNode.on_block_new: Error while validating Proof of Useful Work."
                )))
            }
            BlockValidity::INVALID => {
                return Err(PouwError::InvalidPouw(format!(
                    "PouwNode.on_block_new: Invalid Proof of Useful Work."
                )))
            }
            BlockValidity::VALID => {
                info!("PouwNode.on_block_new: Block has valid proof.");
                let block_payload: Solution =
                    match serde_json::from_slice::<Solution>(&block.payload) {
                        Ok(block_payload) => {
                            info!("PouwNode.on_block_new: Block payload:");
                            info!(" - solution          {:?}", &block_payload.solution);
                            info!(" - problem           {:?}", &block_payload.problem);
                            info!(" - hyperparams       {:?}", &block_payload.hyperparams);
                            info!(" - metric            {:?}", &block_payload.metric);
                            info!(" - objective         {:?}", &block_payload.objective);
                            info!(" - node_slot         {:?}", &block_payload.node_slot);
                            info!(" - valid             {:?}", &block_payload.valid);
                            info!(" - valid_solutions:  {:?}", &block_payload.valid_solutions);
                            info!(" - invalid_problems: {:?}", &block_payload.invalid_problems);
                            block_payload
                        }
                        Err(e) => {
                            let message = format!(
                                "PouwNode.on_block_new: Error while serializing block payload: {}",
                                e
                            );
                            return Err(PouwError::InternalError(message));
                        }
                    };
                self.valid_blocks.insert(&block, Some(block_payload));
            }
        }

        Ok(())
    }

    // Validate the block's Proof of Useful Work.
    async fn validate_pouw(&self, block: &Block) -> BlockValidity {
        info!(
            "PouwNode.validate_pouw: Validating block {} / {}",
            block.block_num,
            hex::encode(&block.block_id)
        );

        // get block payload to validate pouw
        let block_payload: Solution = match serde_json::from_slice::<Solution>(&block.payload) {
            Ok(block_payload) => {
                trace!("PouwNode.validate_pouw: Block payload:");
                trace!(" - solution          {:?}", &block_payload.solution);
                trace!(" - problem           {:?}", &block_payload.problem);
                trace!(" - hyperparams       {:?}", &block_payload.hyperparams);
                trace!(" - metric            {:?}", &block_payload.metric);
                trace!(" - objective         {:?}", &block_payload.objective);
                trace!(" - node_slot         {:?}", &block_payload.node_slot);
                trace!(" - valid             {:?}", &block_payload.valid);
                trace!(" - valid_solutions:  {:?}", &block_payload.valid_solutions);
                trace!(" - invalid_problems: {:?}", &block_payload.invalid_problems);
                block_payload
            }
            Err(e) => {
                error!(
                    "PouwNode.validate_pouw: (INVALID) Block payload invalid: {}",
                    e
                );
                return BlockValidity::INVALID;
            }
        };

        info!("PouwNode.validate_pouw: Getting available problems...");
        let problems_dag: Dag = match self.get_problems(&block_payload.invalid_problems).await {
            Ok(problems_dag) => {
                info!(
                    "PouwNode.validate_pouw: Available problems: {:?}",
                    problems_dag
                );
                problems_dag
            }
            Err(PouwError::NoProblemsAvailable(e)) => {
                if block_payload.problem != "PoW" {
                    error!("PouwNode.validate_pouw: (ERROR) Error while getting available problems. Error: {}", e);
                    return BlockValidity::INVALID;
                } else {
                    info!("PouwNode.validate_pouw: No problems available.");
                    return self.validate_pow(block_payload, &block.summary);
                }
            }
            Err(e) => {
                error!("PouwNode.validate_pouw: (ERROR) Error while getting available problems. Error: {}", e);
                return BlockValidity::ERROR;
            }
        };

        // select problem based on previous block and compare
        info!("PouwNode.validate_pouw: Checking problem selection...");
        let problem_cid: String = match self
            .select_problem_from_seed(problems_dag, &block.previous_id)
            .await
        {
            Ok(problem_cid) => {
                info!(
                    "PouwNode.validate_pouw: Selected problem CID: {}",
                    problem_cid
                );
                info!(
                    "PouwNode.validate_pouw: Block payload problem CID: {}",
                    block_payload.problem
                );
                if problem_cid != block_payload.problem {
                    error!("PouwNode.validate_pouw: (INVALID) Problem selected incorrectly.");
                    return BlockValidity::INVALID;
                } else {
                    info!("PouwNode.validate_pouw: Problem was selected correctly.");
                    problem_cid
                }
            }
            Err(e) => {
                error!(
                    "PouwNode.validate_pouw: (ERROR) Error while selecting problem. Error: {}",
                    e
                );
                return BlockValidity::ERROR;
            }
        };

        // get problem from ipfs
        let get_dag_response: reqwest::Response = match self.get_dag_from_ipfs(&problem_cid).await {
            Ok(response) => response,
            Err(e) => {
                error!("PouwNode.validate_pouw: (ERROR) Error while getting problem from IPFS. Error: {}", e);
                return BlockValidity::ERROR;
            }
        };
        let body: String = match get_dag_response.text().await {
            Ok(body) => body,
            Err(e) => {
                error!("PouwNode.validate_pouw: (ERROR) Error while getting problem from IPFS. Error: {}", e);
                return BlockValidity::ERROR;
            }
        };
        let problem_dag: Dag = match serde_json::from_str(&body) {
            Ok(dag) => dag,
            Err(e) => {
                error!("PouwNode.validate_pouw: (ERROR) Error while getting problem from IPFS. Error: {}", e);
                return BlockValidity::ERROR;
            }
        };

        // check hyperparameters
        info!("PouwNode.validate_pouw: Checking hyperparameters selection...");
        let hyperparam_link = &problem_dag.links[1];
        if block_payload.node_slot >= self.expected_candidates {
            error!(
                "PouwNode.validate_pouw: (INVALID) Node slot {} is outside expected range 0..{}.",
                block_payload.node_slot, self.expected_candidates
            );
            return BlockValidity::INVALID;
        }

        let selected_hyperparams: String = match self
            .select_hyperparameters(&hyperparam_link, block_payload.node_slot)
            .await
        {
            Ok(hyperparams) => {
                if let Some(hyperparams) = hyperparams {
                    info!(
                        "PouwNode.validate_pouw: Selected hyperparameters: {}",
                        hyperparams
                    );
                    info!(
                        "PouwNode.validate_pouw: Block payload hypermarameters: {}",
                        block_payload.hyperparams
                    );
                    if hyperparams != block_payload.hyperparams {
                        error!("PouwNode.validate_pouw: (INVALID) Hyperparameters selected incorrectly.");
                        return BlockValidity::INVALID;
                    } else {
                        info!("PouwNode.validate_pouw: Hyperparameters selected correctly.");
                    }
                    hyperparams
                } else {
                    error!("PouwNode.validate_pouw: (ERROR) No hyperparameters selected.");
                    return BlockValidity::ERROR;
                }
            }
            Err(e) => {
                error!(
                    "PouwNode.validate_pouw: (ERROR) while selecting hyperparameters. Error: {}",
                    e
                );
                return BlockValidity::ERROR;
            }
        };

        // get solution from ipfs
        info!("PouwNode.validate_pouw: Checking solution...");
        let mut solution_cid =
            serde_json::to_string(&block_payload.solution).unwrap_or("".to_string());
        solution_cid = solution_cid[1..solution_cid.len() - 1].to_string();
        info!("PouwNode.validate_pouw: Solution cid: {}", solution_cid);
        let model_cid = &problem_dag.links[0].Cid.cid;
        let solution_archive_path = format!("/train_output/{}", model_cid);
        let solution_output_path = format!("/train_output/{}_output", model_cid);
        let _ = fs::remove_file(&solution_archive_path);
        let _ = fs::remove_dir_all(&solution_output_path);

        match self.get_data_from_ipfs(&solution_cid).await {
            Ok(response) => {
                if response.status().is_success() {
                    let output_path = format!("/train_output");
                    // unpacks solution cid tar into model cid tar
                    match self.save_and_unpack_response(response, &output_path).await {
                        Ok(()) => {
                            let downloaded_path = format!("{}/{}", output_path, solution_cid);
                            if Path::new(&downloaded_path).exists() {
                                if let Err(e) = fs::rename(&downloaded_path, &solution_archive_path)
                                {
                                    error!(
                                        "PouwNode.validate_pouw: (ERROR) Failed to normalize solution archive name: {}",
                                        e
                                    );
                                    return BlockValidity::ERROR;
                                }
                            }
                            info!("PouwNode.validate_pouw: Response successful: got solution from ipfs, cid: {}", &problem_cid);
                            info!(
                                "PouwNode.validate_pouw: Solution .tar archive saved: {}/{}",
                                output_path, model_cid
                            );
                            info!("PouwNode.validate_pouw: Checking contents of the solution .tar archive...");
                            match self.check_tar_contents(
                                &output_path,
                                &model_cid,
                                &"training_output.txt".to_string(),
                            ) {
                                Ok(found) => {
                                    if !found {
                                        error!("PouwNode.validate_pouw: (INVALID) Solution .tar archive missing files.");
                                        return BlockValidity::INVALID;
                                    }
                                }
                                Err(e) => {
                                    error!("PouwNode.validate_pouw: (ERROR) Error processing tar archive: {}", e);
                                    return BlockValidity::ERROR;
                                }
                            }
                        }
                        Err(e) => {
                            error!("PouwNode.validate_pouw: (ERROR) Error while saving solution from IPFS. Error: {}", e);
                            return BlockValidity::ERROR;
                        }
                    };
                } else {
                    error!("PouwNode.validate_pouw: (INVALID) Solution is not available on IPFS.");
                    return BlockValidity::INVALID;
                }
            }
            Err(e) => {
                error!("PouwNode.validate_pouw: (ERROR) Error while getting solution from IPFS. Error: {}", e);
                return BlockValidity::ERROR;
            }
        };

        let image_name = match self.load_docker_image(&problem_dag.links[0]).await {
            Ok(image_name) => {
                info!(
                    "PouwNode.validate_pouw: Loaded model with image name: {:?}",
                    &image_name
                );
                image_name
            }
            Err(e) => {
                error!("PouwNode.validate_pouw: (ERROR) Error while loading docker image for testing problem. Error: {}", e);
                return BlockValidity::ERROR;
            }
        };

        let metric_spec = match self.read_metric_spec(&problem_dag.links[2]).await {
            Ok(metric_spec) => metric_spec,
            Err(e) => {
                error!(
                    "PouwNode.validate_pouw: (ERROR) Error processing metric specification: {}",
                    e
                );
                return BlockValidity::ERROR;
            }
        };

        match self
            .test(
                &image_name,
                selected_hyperparams,
                model_cid.clone(),
                block_payload.node_slot,
            )
            .await
        {
            Ok(()) => {}
            Err(e) => {
                error!(
                    "PouwNode.validate_pouw: (INVALID) Error while testing: {}",
                    e
                );
                return BlockValidity::INVALID;
            }
        }

        let output_path = format!("/test_output");
        info!("PouwNode.validate_pouw: Checking contents of the testing solution .tar archive...");
        match self.check_tar_contents(&output_path, &model_cid, &"testing_output.txt".to_string()) {
            Ok(found) => {
                if !found {
                    error!("PouwNode.validate_pouw: (INVALID) Testing output missing files.");
                    return BlockValidity::INVALID;
                }
            }
            Err(e) => {
                error!(
                    "PouwNode.validate_pouw: (ERROR) Error processing tar archive: {}",
                    e
                );
                return BlockValidity::ERROR;
            }
        }

        match self.check_testing_output(&model_cid, block_payload, metric_spec) {
            Ok(contents) => info!(
                "PouwNode.validate_pouw: The contents match and are: {}",
                contents
            ),
            Err(e) => {
                error!(
                    "PouwNode.validate_pouw: Error comparing output files: {}",
                    e
                );
                return BlockValidity::INVALID;
            }
        }

        BlockValidity::VALID
    }

    fn check_testing_output(
        &self,
        cid: &str,
        payload: Solution,
        metric_spec: (f64, String),
    ) -> Result<String, io::Error> {
        debug!("PouwNode.check_testing_output: Checking testing outputs...");

        let train_path = format!(
            "/train_output/{}_output/train_output/training_output.txt",
            cid
        );
        let test_path = format!("/test_output/{}_output/test_output/testing_output.txt", cid);

        let train_contents = fs::read_to_string(&train_path)?;
        let test_contents = fs::read_to_string(&test_path)?;

        let train_num: f64 = train_contents.trim().parse().map_err(|_| {
            io::Error::new(
                ErrorKind::InvalidData,
                "Training output is not a valid decimal number.",
            )
        })?;
        let test_num: f64 = test_contents.trim().parse().map_err(|_| {
            io::Error::new(
                ErrorKind::InvalidData,
                "Testing output is not a valid decimal number.",
            )
        })?;

        let valid = if metric_spec.1 == "max" {
            train_num >= metric_spec.0
        } else {
            train_num <= metric_spec.0
        };

        let payload_matches =
            (train_num - payload.metric).abs() < 1e-9 && payload.objective == metric_spec.1;

        if (train_num - test_num).abs() < 1e-9 && valid == payload.valid && payload_matches {
            info!(
                "PouwNode.check_testing_output: The outputs match: {}",
                train_contents.trim().to_string()
            );
            Ok(train_contents.trim().to_string())
        } else {
            Err(io::Error::new(
                ErrorKind::Other,
                "Training, testing, payload metric, objective, or valid claim does not match.",
            ))
        }
    }

    async fn save_and_unpack_response(
        &self,
        response: reqwest::Response,
        output_path: &String,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_path = PathBuf::from("temp.tar");

        // atream and save the tar file
        let mut file = File::create(&temp_path).await?;
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let data = chunk?;
            file.write_all(&data).await?;
        }

        // open and unpack the tar file
        let file = std::fs::File::open(&temp_path).unwrap();

        let reader = std::io::BufReader::new(file);
        let mut archive = Archive::new(reader);
        archive.unpack(&output_path)?;

        remove_file(&temp_path).await?;

        Ok(())
    }

    fn check_tar_contents(
        &self,
        dir: &str,
        filename: &str,
        desired_content: &String,
    ) -> io::Result<bool> {
        debug!("PouwNode.check_tar_contents: Checking tar archive contents...");

        let input_path = Path::new(dir).join(filename);
        let file = fs::File::open(&input_path)?;
        let reader = std::io::BufReader::new(file);
        let mut archive = Archive::new(reader);

        let mut unpack = false;

        for entry in archive.entries()? {
            let entry = entry?;
            let path = entry.path()?;
            trace!("PouwNode.check_tar_contents: File: {:?}", path);

            if path.ends_with(desired_content) {
                trace!(
                    "PouwNode.check_tar_contents: Found specific file: {}",
                    desired_content
                );
                unpack = true;
                break;
            }
        }

        if unpack {
            trace!("PouwNode.check_tar_contents: Unpacking archive...");
            let output_path = Path::new(dir).join(format!("{}_output", filename));
            fs::create_dir_all(&output_path)?;

            let file = fs::File::open(&input_path)?;
            let reader = std::io::BufReader::new(file);
            let mut archive = Archive::new(reader);

            archive.unpack(&output_path)?;

            Ok(true)
        } else {
            return Ok(false);
        }
    }

    async fn test(
        &self,
        image_name: &String,
        hyperparameters: String,
        problem_cid: String,
        candidate_slot: usize,
    ) -> Result<(), Box<dyn std::error::Error>> {
        debug!("PouwNode.test: Testing...");

        let name = format!("pouw_problem:{}", image_name.clone());

        let container_options = ContainerOptions::builder(&name)
            .volumes(vec!["/var/run/docker.sock:/var/run/docker.sock"])
            .cmd(vec!["test", &hyperparameters])
            .build();

        let container = match self.docker.containers().create(&container_options).await {
            Ok(container) => {
                trace!("PouwNode.test: Container created: {}", &container.id);
                let container = self.docker.containers().get(&container.id);

                let train_output = format!("/train_output/{}", image_name);
                let mut file = File::open(&train_output).await?;
                let mut tar_contents = Vec::new();
                file.read_to_end(&mut tar_contents).await?;

                let tar_stream = hyper::body::Bytes::from(tar_contents);
                container.copy_to(Path::new("/"), tar_stream.into()).await?;

                match container.start().await {
                    Ok(()) => {}
                    Err(e) => return Err(Box::new(e)),
                };

                let _container_result = container.wait().await;
                container
            }
            Err(e) => return Err(Box::new(e)),
        };

        trace!("PouwNode.test: Container finished.");

        trace!("PouwNode.test: Copying outputs from container...");
        let stream = container.copy_from(Path::new("/test_output"));
        if let Err(e) = self
            .save_stream_to_file(stream, &format!("/test_output/{}", image_name))
            .await
        {
            error!("PouwNode.test: Failed to write to file: {}", e);
        }

        trace!("PouwNode.test: Unpacking output archive...");
        let file = std::fs::File::open(format!("/test_output/{}", image_name))?;
        let reader = std::io::BufReader::new(file);
        let mut archive = Archive::new(reader);

        let output_dir = format!("/test_output/{}_output", problem_cid);
        let _ = fs::remove_dir_all(&output_dir);
        let _ = fs::create_dir_all(&output_dir);
        archive.unpack(&output_dir)?;
        trace!("PouwNode.test: Output archive unpacked to: {}", output_dir);

        let candidate_output_dir =
            format!("/test_output/local/slot-{}/{}", candidate_slot, problem_cid,);
        let _ = fs::remove_dir_all(&candidate_output_dir);
        fs::create_dir_all(&candidate_output_dir)?;
        let file = std::fs::File::open(format!("/test_output/{}", image_name))?;
        let reader = std::io::BufReader::new(file);
        let mut archive = Archive::new(reader);
        archive.unpack(&candidate_output_dir)?;

        Ok(())
    }

    pub async fn try_publish(
        &mut self,
        pow: &mut bool,
        invalid_problems: &mut Vec<String>,
        interrupt: &Arc<AtomicBool>,
    ) -> Result<(), PouwError> {
        info!("PouwNode.try_publish: Publishing a block...");
        self.handle_updates(interrupt).await?;
        if self.awaiting_commit {
            tokio::time::sleep(Duration::from_millis(50)).await;
            return Ok(());
        }

        // 1. init
        if self.block_initialized == false {
            info!("PouwNode.try_publish: Initializing block...");
            match self.initialize_block().await {
                Ok(_) => {
                    info!("PouwNode.try_publish: Block initialized successfully.");
                    self.block_initialized = true;
                }
                Err(e) => {
                    trace!("PouwNode.try_publish: Error initializing block: {:?}", e);
                    return Err(e);
                }
            }
        } else {
            info!("PouwNode.try_publish: Block with current chain head already initialized.");
        }

        // 2. PoUW / PoW
        let mut result = Vec::new();
        let mut attempts = 0;
        let empty_summary = Vec::new();
        loop {
            if *pow {
                let summary: Vec<u8>;
                loop {
                    if let Err(err) = self.handle_updates(interrupt).await {
                        if matches!(err, PouwError::TimerInterrupt(_)) && self.block_initialized {
                            match self.validator.cancel_block() {
                                Ok(()) => {
                                    info!("PouwNode.try_publish: Cancelled stale publisher block after timer interrupt.");
                                }
                                Err(cancel_err) => {
                                    debug!("PouwNode.try_publish: Could not cancel stale publisher block: {:?}", cancel_err);
                                }
                            }
                            self.block_initialized = false;
                        }
                        return Err(err);
                    }

                    match self.summarize_block().await {
                        Some(sum) => {
                            info!("PouwNode.try_publish: Summarized block.");
                            summary = sum;
                            break;
                        }
                        None => continue,
                    };
                }
                result = self.proof_of_work(&invalid_problems, &summary)?;
                *pow = false;
                break;
            }
            match self
                .perform_useful_work(&empty_summary, invalid_problems, interrupt, attempts)
                .await
            {
                Ok(res) => {
                    result = res;
                    break;
                }
                Err(PouwError::ShutDown()) => {
                    error!("PouwNode.try_publish: Shutting down...");
                    break;
                }
                Err(PouwError::CommitingBlock(block_id)) => {
                    error!("PouwNode.try_publish: Received commit on block.");
                    for problem in invalid_problems.clone() {
                        if problem != "PoW" {
                            self.all_invalid_problems.insert(problem.to_string());
                        }
                    }
                    return Err(PouwError::CommitingBlock(block_id));
                }
                Err(PouwError::InvalidProblem(cid)) => {
                    error!("PouwNode.try_publish: Invalid problem encountered: {}", cid);
                    invalid_problems.push(cid);
                }
                Err(PouwError::NoProblemsAvailable(_)) => {
                    error!("PouwNode.try_publish: No problems available: Falling back to PoW.");
                    *pow = true;
                }
                Err(_) => {
                    if attempts >= self.retry_attempts {
                        error!(
                            "PouwNode.try_publish: Too many failures in performing useful work."
                        );

                        for problem in invalid_problems.clone() {
                            if problem != "PoW" {
                                self.all_invalid_problems.insert(problem.to_string());
                            }
                        }
                        return Err(PouwError::InternalError(
                            "Maximum attempts reached in performing useful work.".to_string(),
                        ));
                    }
                    attempts += 1;
                    for problem in invalid_problems.clone() {
                        if problem != "PoW" {
                            self.all_invalid_problems.insert(problem.to_string());
                        }
                    }
                    info!(
                        "PouwNode.try_publish: Retrying due to internal error... Attempt: {}",
                        attempts
                    );
                    continue;
                }
            }
        }

        for problem in invalid_problems {
            if problem != "PoW" {
                self.all_invalid_problems.insert(problem.to_string());
            }
        }

        // 4. finalize
        match self.finalize_block(result).await {
            Some(block_id) => {
                self.block_initialized = false;
                self.awaiting_commit = true;
                info!(
                    "PouwNode.try_publish: Finalized block: {}",
                    hex::encode(block_id)
                );
            }
            None => {
                self.block_initialized = false;
                error!("PouwNode.try_publish: Block could not be finalized.")
            }
        }

        Ok(())
    }

    pub fn find_nonce(&self, data: &[u8]) -> u64 {
        let mut nonce = 0;
        let mut prefix = "".to_string();

        info!(
            "PouwNode.find_nonce: Current difficulty: {}",
            self.pow_difficulty
        );
        if self.pow_difficulty > 0 {
            prefix = "0".repeat(self.pow_difficulty);
        }

        loop {
            let mut hasher = DefaultHasher::new();
            hasher.write(data);
            hasher.write_u64(nonce);
            let hash = hasher.finish();
            if format!("{}", hash).starts_with(&prefix) {
                return nonce;
            }
            nonce += 1;
        }
    }

    fn proof_of_work(
        &self,
        invalid_problems: &Vec<String>,
        summary: &Vec<u8>,
    ) -> Result<Vec<u8>, PouwError> {
        debug!("PouwNode.proof_of_work: Searching for nonce...");
        let nonce = self.find_nonce(&summary);
        info!("PouwNode.proof_of_work: Nonce found: {}", nonce);

        let solution: Solution = Solution {
            solution: nonce.to_string(),
            problem: "PoW".to_owned(),
            hyperparams: "".to_owned(),
            metric: 0.0,
            objective: "max".to_owned(),
            node_slot: self.node_slot,
            valid: true,
            valid_solutions: vec![],
            invalid_problems: invalid_problems.to_vec(),
        };

        let serialized: String = match serde_json::to_string(&solution) {
            Ok(serialized) => serialized,
            Err(e) => {
                let message = format!(
                    "PouwNode.proof_of_work: Error while serializing solution: {}",
                    e
                );
                return Err(PouwError::InternalError(message));
            }
        };

        Ok(serialized.into_bytes())
    }

    fn validate_pow(&self, block_payload: Solution, data: &[u8]) -> BlockValidity {
        debug!("PouwNode.validate_pow: Validating Proof of Work.");

        let nonce: u64 = match block_payload.solution.parse::<u64>() {
            Ok(n) => n,
            Err(_) => {
                error!("PouwNode.validate_pow: Failed to parse nonce from solution.");
                return BlockValidity::INVALID;
            }
        };

        let mut hasher = DefaultHasher::new();
        hasher.write(data);
        hasher.write_u64(nonce);
        let hash = hasher.finish();
        let computed_hash = format!("{:x}", hash);

        let mut prefix = "".to_string();
        if self.pow_difficulty > 0 {
            prefix = "0".repeat(self.pow_difficulty);
        }

        if computed_hash.starts_with(&prefix) {
            debug!("PouwNode.validate_pow: Proof of Work is valid.");
            BlockValidity::VALID
        } else {
            error!(
                "PouwNode.validate_pow: Computed hash does not meet the difficulty requirement."
            );
            BlockValidity::INVALID
        }
    }

    async fn initialize_block(&mut self) -> Result<(), PouwError> {
        let chain_head_id = &self.chain_head.block_id;

        let result = self
            .validator
            .initialize_block(Some(chain_head_id.to_vec()))
            .map_err(|err| {
                PouwError::ServiceError(
                    "PouwNode.initialize_block(): Failed to initialize block.".to_string(),
                    err,
                )
            });

        result
    }

    async fn summarize_block(&mut self) -> Option<Vec<u8>> {
        match self.validator.summarize_block() {
            Ok(summary) => Some(summary),
            Err(e) => match e {
                SawError::BlockNotReady => {
                    trace!("PouwNode.summarize_block(): Block not ready to be summarized.");
                    None
                }
                SawError::InvalidState(_) => {
                    trace!("PouwNode.summarize_block(): Block cannot be summarized.");
                    None
                }
                _ => {
                    error!("PouwNode.summarize_block(): Unexpected error during block summarization: {:?}", e);
                    None
                }
            },
        }
    }

    async fn finalize_block(&mut self, data: Vec<u8>) -> Option<Vec<u8>> {
        match self.validator.finalize_block(data) {
            Ok(block_id) => Some(block_id),
            Err(e) => match e {
                SawError::BlockNotReady => {
                    debug!("PouwNode.finalize_block(): Block not ready to be finalized.");
                    None
                }
                SawError::InvalidState(_) => {
                    warn!("PouwNode.finalize_block(): Block cannot be finalized.");
                    None
                }
                _ => {
                    error!("PouwNode.finalize_block(): Unexpected error during block finalization: {:?}", e);
                    None
                }
            },
        }
    }

    async fn perform_useful_work(
        &mut self,
        _summary: &Vec<u8>,
        invalid_problems: &mut Vec<String>,
        interrupt: &Arc<AtomicBool>,
        attempts: u32,
    ) -> Result<Vec<u8>, PouwError> {
        self.handle_updates(interrupt).await?;
        let problems_dag: Dag = match self.get_problems(invalid_problems).await {
            Ok(problems_dag) => {
                info!(
                    "PouwNode.perform_useful_work: Available problems: {:?}",
                    problems_dag.links
                );
                problems_dag
            }
            Err(e) => match e {
                PouwError::NoProblemsAvailable(msg) => {
                    return Err(PouwError::NoProblemsAvailable(msg));
                }
                _ => {
                    let message = format!("PouwNode.perform_useful_work: Error while getting available problems: {:?}", e);
                    error!("{}", message);
                    return Err(PouwError::InternalError(message));
                }
            },
        };

        self.handle_updates(interrupt).await?;
        let problem_cid: String = match self.select_problem(problems_dag).await {
            Ok(problem_cid) => {
                info!(
                    "PouwNode.perform_useful_work: Selected problem CID: {}",
                    problem_cid
                );
                problem_cid
            }
            Err(e) => {
                let message = format!(
                    "PouwNode.perform_useful_work: Error while selecting problem: {}",
                    e
                );
                error!("{}", message);
                return Err(PouwError::InternalError(message));
            }
        };

        if attempts >= self.retry_attempts {
            invalid_problems.push(problem_cid.clone());
        };

        self.handle_updates(interrupt).await?;
        let get_dag_response: reqwest::Response = match self.get_dag_from_ipfs(&problem_cid).await {
            Ok(response) => {
                if response.status() != StatusCode::OK {
                    return Err(PouwError::InvalidProblem(problem_cid));
                } else {
                    response
                }
            }
            Err(e) => {
                let message = format!(
                    "PouwNode.perform_useful_work: Error while getting problem from IPFS: {}",
                    e
                );
                error!("{}", message);
                return Err(PouwError::InternalError(message));
            }
        };

        self.handle_updates(interrupt).await?;
        let body: String = match get_dag_response.text().await {
            Ok(body) => body,
            Err(e) => {
                let message = format!(
                    "PouwNode.perform_useful_work: Error while getting problem from IPFS: {}",
                    e
                );
                error!("{}", message);
                return Err(PouwError::InternalError(message));
            }
        };

        self.handle_updates(interrupt).await?;
        let problem_dag: Dag = match serde_json::from_str(&body) {
            Ok(dag) => {
                info!(
                    "PouwNode.perform_useful_work: Problem DAG recieved from IPFS: {:?}",
                    dag
                );
                dag
            }
            Err(e) => {
                let message = format!(
                    "PouwNode.perform_useful_work: Error while getting problem from IPFS: {}",
                    e
                );
                error!("{}", message);
                return Err(PouwError::InternalError(message));
            }
        };

        self.handle_updates(interrupt).await?;
        let hyperparameters = match self
            .select_hyperparameters(&problem_dag.links[1], self.node_slot)
            .await
        {
            Ok(Some(hyperparameters)) => {
                info!(
                    "PouwNode.perform_useful_work: Selected hyperparameters: {:?}",
                    hyperparameters
                );
                hyperparameters
            }
            Ok(None) => {
                let message = format!("PouwNode.perform_useful_work: No hyperparameters selected.");
                error!("{}", message);
                return Err(PouwError::InternalError(message));
            }
            Err(e) => match e {
                PouwError::InvalidProblem(_) => {
                    error!("PouwNode.perform_useful_work: Invalid problem: {}", e);
                    return Err(PouwError::InvalidProblem(problem_cid));
                }
                _ => {
                    let message = format!("PouwNode.perform_useful_work: Error while getting available problems: {:?}", e);
                    error!("{}", message);
                    return Err(PouwError::InternalError(message));
                }
            },
        };

        self.handle_updates(interrupt).await?;
        let metric_spec = match self.read_metric_spec(&problem_dag.links[2]).await {
            Ok(metric_spec) => {
                info!(
                    "PouwNode.perform_useful_work: Performance metric specification: {:?}",
                    metric_spec
                );
                metric_spec
            }
            Err(e) => match e {
                PouwError::InvalidProblem(_) => {
                    error!("PouwNode.perform_useful_work: Invalid problem: {}", e);
                    return Err(PouwError::InvalidProblem(problem_cid));
                }
                _ => {
                    let message = format!("PouwNode.perform_useful_work: Error while getting available problems: {:?}", e);
                    error!("{}", message);
                    return Err(PouwError::InternalError(message));
                }
            },
        };

        self.handle_updates(interrupt).await?;
        let cid = match self.load_docker_image(&problem_dag.links[0]).await {
            Ok(image_name) => image_name,
            Err(e) => {
                let message = format!(
                    "PouwNode.perform_useful_work: Error while loading model docker image: {}",
                    e
                );
                error!("{}", message);
                return Err(PouwError::InternalError(message));
            }
        };

        self.handle_updates(interrupt).await?;
        let training_output = match self.train(&cid, &hyperparameters, interrupt).await {
            Ok(training_output) => training_output,
            Err(PouwError::CommitingBlock(block_id)) => {
                return Err(PouwError::CommitingBlock(block_id))
            }
            Err(PouwError::TimerInterrupt(message)) => {
                return Err(PouwError::TimerInterrupt(message))
            }
            Err(PouwError::ShutDown()) => return Err(PouwError::ShutDown()),
            Err(e) => {
                let message = format!(
                    "PouwNode.perform_useful_work: Error while training a model: {}",
                    e
                );
                error!("{}", message);
                return Err(PouwError::InternalError(message));
            }
        };
        info!(
            "PouwNode.perform_useful_work: Training metric: {}",
            training_output
        );

        let valid = if metric_spec.1 == "max" {
            training_output >= metric_spec.0
        } else {
            training_output <= metric_spec.0
        };

        self.handle_updates(interrupt).await?;
        let output_cid: String = match self.add_to_ipfs(&cid).await {
            Ok(output_cid) => {
                info!(
                    "PouwNode.perform_useful_work: CID of uploaded solution: {}",
                    output_cid
                );
                output_cid
            }
            Err(e) => {
                let message = format!(
                    "PouwNode.perform_useful_work: Error while adding solution to IPFS: {}",
                    e
                );
                error!("{}", message);
                return Err(PouwError::InternalError(message));
            }
        };

        self.handle_updates(interrupt).await?;
        let mut combined_invalid_problems = invalid_problems.clone();

        combined_invalid_problems.extend(self.all_invalid_problems.iter().cloned());

        let output_data: Solution = Solution {
            solution: output_cid,
            problem: problem_cid.clone(),
            hyperparams: hyperparameters,
            metric: training_output,
            objective: metric_spec.1.clone(),
            node_slot: self.node_slot,
            valid: valid,
            valid_solutions: self.valid_blocks.find_by_problem_cid(&problem_cid),
            invalid_problems: combined_invalid_problems,
        };

        let serialized: String = match serde_json::to_string(&output_data) {
            Ok(serialized) => serialized,
            Err(e) => {
                let message = format!(
                    "PouwNode.perform_useful_work: Error while serializing solution: {}",
                    e
                );
                error!("{}", message);
                return Err(PouwError::InternalError(message));
            }
        };
        let bytes = serialized.into_bytes();

        return Ok(bytes);
    }

    async fn get_data_from_ipfs(&self, cid: &String) -> Result<reqwest::Response, reqwest::Error> {
        debug!("PouwNode.get_data_from_ipfs: Getting data from IPFS...");

        let url = format!("{}/api/v0/get?arg={}", self.ipfs_api, cid);
        let client = reqwest::Client::new();

        client.post(&url).send().await
    }

    async fn get_dag_from_ipfs(&self, cid: &String) -> Result<reqwest::Response, reqwest::Error> {
        debug!("PouwNode.get_dag_from_ipfs: Getting DAG form IPFS...");

        let url = format!("{}/api/v0/dag/get?arg={}", self.ipfs_api, cid);
        let client = reqwest::Client::new();

        let response = client.post(&url).send().await;
        response
    }

    async fn add_to_ipfs(&self, cid: &str) -> Result<String, reqwest::Error> {
        debug!("PouwNode.add_to_ipfs: Adding to IPFS...");

        let url = format!("{}/api/v0/add?", self.ipfs_api);
        let client = reqwest::Client::new();

        let local_archive_path = format!("/train_output/{}-slot-{}", cid, self.node_slot);
        let file = File::open(local_archive_path).await.unwrap();

        let stream = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(file));

        let part = reqwest::multipart::Part::stream(stream)
            .file_name(cid.to_string())
            .mime_str("text/plain")?;

        let form = reqwest::multipart::Form::new().part("txt", part);

        let response = client.post(url).multipart(form).send().await?;

        info!(
            "PouwNode.add_to_ipfs: Response status {:?}",
            response.status()
        );

        let body = response.text().await?;
        let response: IpfsResponse = serde_json::from_str(&body).unwrap();
        let hash = response.Hash;
        info!("PouwNode.add_to_ipfs: Response body: {}", body);

        Ok(hash)
    }

    async fn get_problems(&self, invalid_problems: &Vec<String>) -> Result<Dag, PouwError> {
        debug!("PouwNode.get_problems: Getting available problems...");

        let response = match self.get_state().await {
            Ok(res) => res,
            Err(e) => {
                let message = format!("PouwNode.get_problems: Error while reading state: {}", e);
                error!("{}", message);
                return Err(PouwError::InternalError(message));
            }
        };

        if response.status() != StatusCode::OK {
            let error_json: Value = response.json().await.unwrap_or(json!({}));
            let error_msg = error_json["error"]["message"]
                .as_str()
                .unwrap_or("Request failed, but no message provided.");

            return Err(PouwError::NoProblemsAvailable("".to_owned()));
        }

        let state: Value = match response.json().await {
            Ok(data) => data,
            Err(e) => {
                let message = format!("Failed to parse JSON data from state: {}", e);
                error!("{}", message);
                return Err(PouwError::InternalError(message));
            }
        };

        if let Some(data) = state["data"].as_str() {
            let cid = self.decode_data(&data.into()).map_err(|e| {
                PouwError::InternalError(format!(
                    "Error while decoding data field from state: {}",
                    e
                ))
            })?;

            let response = self.get_dag_from_ipfs(&cid).await.map_err(|e| {
                PouwError::InternalError(format!("Error retrieving DAG from IPFS: {}", e))
            })?;
            let body = response.text().await.map_err(|e| {
                PouwError::InternalError(format!("Failed to read text from HTTP response: {}", e))
            })?;
            let mut dag: Dag = serde_json::from_str(&body).map_err(|e| {
                PouwError::InternalError(format!("Error parsing DAG from JSON: {}", e))
            })?;

            dag.links
                .retain(|link| !self.all_invalid_problems.contains(&link.Cid.cid));
            dag.links
                .retain(|link| !invalid_problems.contains(&link.Cid.cid));

            if dag.links.is_empty() {
                return Err(PouwError::NoProblemsAvailable("".to_owned()));
            }
            Ok(dag)
        } else {
            Err(PouwError::InternalError(
                "No 'data' field available in the response.".to_string(),
            ))
        }
    }

    fn decode_data(&self, data: &Vec<u8>) -> Result<String, base64::DecodeError> {
        let bytes = base64::decode(data)
            .map_err(|e| format!("Error decoding Base64: {}", e))
            .unwrap();
        let decoded = String::from_utf8(bytes)
            .map_err(|e| format!("Failed to convert bytes to string: {:?}", e))
            .unwrap();
        Ok(decoded)
    }

    async fn get_state(&self) -> Result<reqwest::Response, reqwest::Error> {
        debug!("PouwNode.get_state: Getting data from state address...");

        let client = Client::new();
        let url = format!("{}/state/{}", self.rest_api, self.state_address);
        let response = client.get(url).send().await;
        response
    }

    async fn select_problem(&self, problems: Dag) -> Result<String, PouwError> {
        let seed_block_id = self.chain_head.block_id.clone();
        self.select_problem_from_seed(problems, &seed_block_id)
            .await
    }

    async fn select_problem_from_seed(
        &self,
        problems: Dag,
        seed_block_id: &[u8],
    ) -> Result<String, PouwError> {
        debug!("PouwNode.select_problem: Selecting a problem...");

        let block_id_bytes: &[u8] = seed_block_id;
        let mut hasher = DefaultHasher::new();
        block_id_bytes.hash(&mut hasher);
        let hash_value = hasher.finish();

        trace!("PouwNode.select_problem: Chain head hash: {}", hash_value);

        let mut weighted_problems = HashMap::new();
        let mut total_weight = 0;

        let cids: Vec<String> = problems
            .links
            .iter()
            .map(|link| link.Cid.cid.clone())
            .collect();
        for (index, _) in cids.iter().enumerate() {
            // Older problems have higher weight by using simple weighting
            let weight = (index + 1) * 100;
            weighted_problems.insert(index, weight);
            total_weight += weight;
        }
        trace!(
            "PouwNode.select_problem: Weighted problems: {:?}",
            weighted_problems
        );

        let mut accumulated_weight = 0;

        let mut rng = StdRng::seed_from_u64(hash_value);
        let selection_point = rng.gen_range(0..total_weight) as u64;

        trace!(
            "PouwNode.select_problem: Selection point: {}",
            selection_point
        );

        if let Some(selected_cid) = cids.iter().enumerate().find_map(|(index, cid)| {
            accumulated_weight += weighted_problems.get(&index).cloned().unwrap_or_default() as u64;
            trace!("PouwNode.select_problem: Accumulated weight: {}", accumulated_weight);
            
            if selection_point < accumulated_weight {
                trace!("PouwNode.select_problem: Selection point is lesser then accumulated weight, selected problem: {}", cid.clone());
                Some(cid.clone())
            } else {
                None
            }
        }) {
            Ok(selected_cid.to_string())
        } else {
            Err(PouwError::InternalError("Failed to select a CID.".to_string()))
        }
    }

    async fn read_metric_spec(&self, metric_link: &Link) -> Result<(f64, String), PouwError> {
        debug!("PouwNode.read_metric_spec: Reading performance metric specification...");

        let contents = self
            .read_file_contents(metric_link)
            .await
            .map_err(|e| e.into())?;

        let re = Regex::new(r"^([0-9]+(?:\.[0-9]+)?);(min|max)$").unwrap();

        if let Some(captures) = re.captures(&contents.trim()) {
            let number_str = captures
                .get(1)
                .ok_or_else(|| {
                    PouwError::InvalidProblem(
                        "PouwNode.read_metric_spec: Failed to capture the number.".to_owned(),
                    )
                })?
                .as_str();
            let number_f = number_str.parse::<f64>().map_err(|_| {
                PouwError::InvalidProblem(
                    "PouwNode.read_metric_spec: Failed to parse the number.".to_owned(),
                )
            })?;

            let min_max = captures
                .get(2)
                .ok_or_else(|| {
                    PouwError::InvalidProblem(
                        "PouwNode.read_metric_spec: Failed to capture the min/max indicator."
                            .to_owned(),
                    )
                })?
                .as_str()
                .to_string();

            Ok((number_f, min_max))
        } else {
            Err(PouwError::InvalidProblem(
                "PouwNode.read_metric_spec: Invalid performance metric specification.".to_owned(),
            ))
        }
    }

    async fn select_hyperparameters(
        &self,
        hyperparam_link: &Link,
        node_slot: usize,
    ) -> Result<Option<String>, PouwError> {
        debug!("PouwNode.select_hyperparameters: Selecting hyperparameters...");
        let contents = match self.read_file_contents(hyperparam_link).await {
            Ok(contents) => contents,
            Err(e) => return Err(e),
        };

        let hyperparameters = match serde_json::from_str::<Value>(&contents) {
            Ok(hyperparameters) => hyperparameters,
            Err(e) => {
                return Err(PouwError::InternalError(format!(
                    "JSON parsing error: {}",
                    e
                )))
            }
        };

        trace!(
            "PouwNode.select_hyperparameters: Hyperparameters: {:?}",
            contents
        );

        if let Value::Object(map) = hyperparameters {
            if let Some(Value::Array(configurations)) = map.get("configurations") {
                if configurations.is_empty() {
                    return Ok(None);
                }

                let selected_index = node_slot % configurations.len();
                let hyperparameters_str = serde_json::to_string(
                    configurations.get(selected_index).unwrap(),
                )
                .map_err(|e| {
                    PouwError::InternalError(format!("Error serializing hyperparameters: {}", e))
                })?;

                trace!(
                    "PouwNode.select_hyperparameters: Number of configurations: {:?}",
                    configurations.len()
                );
                trace!(
                    "PouwNode.select_hyperparameters: Node slot:                {:?}",
                    node_slot
                );
                trace!(
                    "PouwNode.select_hyperparameters: Selected index:           {:?}",
                    selected_index
                );
                trace!(
                    "PouwNode.select_hyperparameters: Selected hyperparameters: {:?}",
                    hyperparameters_str
                );

                return Ok(Some(hyperparameters_str));
            }

            let all_combinations = map
                .into_iter()
                .map(|(_, values)| values.as_array().unwrap_or(&vec![]).to_vec())
                .multi_cartesian_product()
                .collect::<Vec<_>>();

            if all_combinations.is_empty() {
                return Ok(None);
            }
            let selected_index = node_slot % all_combinations.len();
            let hyperparameters_str = serde_json::to_string(
                &all_combinations.get(selected_index).unwrap(),
            )
            .map_err(|e| {
                PouwError::InternalError(format!("Error serializing hyperparameters: {}", e))
            })?;

            trace!(
                "PouwNode.select_hyperparameters: Number of all combinations: {:?}",
                all_combinations.len()
            );
            trace!(
                "PouwNode.select_hyperparameters: Node slot:                  {:?}",
                node_slot
            );
            trace!(
                "PouwNode.select_hyperparameters: Selected index:             {:?}",
                selected_index
            );
            trace!(
                "PouwNode.select_hyperparameters: Selected hyperparameters:   {:?}",
                hyperparameters_str
            );

            return Ok(Some(hyperparameters_str));
        } else {
            return Err(PouwError::InvalidProblem(
                "Expected a JSON object at the root of the document.".to_owned(),
            ));
        }
    }

    async fn read_file_contents(&self, link: &Link) -> Result<String, PouwError> {
        let cid = &link.Cid.cid;
        let name = &link.Name;
        debug!(
            "PouwNode.read_file_contents: Reading contents of file: {} {}",
            name, cid
        );

        let response = match self.get_data_from_ipfs(cid).await {
            Ok(response) if response.status() == StatusCode::OK => response,
            Ok(response) => {
                let status = response.status();
                return Err(PouwError::InternalError(format!(
                    "PouwNode.read_file_contents: Failed to fetch data with status: {}",
                    status
                )));
            }
            Err(e) => {
                return Err(PouwError::InternalError(format!(
                    "PouwNode.read_file_contents: Network error while fetching data: {}",
                    e
                )))
            }
        };

        let bytes = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(e) => {
                return Err(PouwError::InternalError(format!(
                    "PouwNode.read_file_contents: Failed to read bytes from response: {}",
                    e
                )))
            }
        };

        let mut archive = Archive::new(&*bytes);
        let entries = match archive.entries() {
            Ok(entries) => entries,
            Err(e) => {
                return Err(PouwError::InternalError(format!(
                    "PouwNode.read_file_contents: Failed to read archive entries: {}",
                    e
                )))
            }
        };

        for entry_result in entries {
            let mut entry = match entry_result {
                Ok(entry) => entry,
                Err(e) => {
                    return Err(PouwError::InternalError(format!(
                        "PouwNode.read_file_contents: Failed to process archive entry: {}",
                        e
                    )))
                }
            };

            let path = match entry.path() {
                Ok(path) => path,
                Err(e) => {
                    return Err(PouwError::InternalError(format!(
                        "PouwNode.read_file_contents: Failed to get entry path: {}",
                        e
                    )))
                }
            };

            if path.ends_with(cid) {
                let mut contents = String::new();
                if let Err(e) = entry.read_to_string(&mut contents) {
                    return Err(PouwError::InternalError(format!(
                        "PouwNode.read_file_contents: Failed to read entry to string: {}",
                        e
                    )));
                }
                return Ok(contents);
            }
        }

        Err(PouwError::InvalidProblem(
            "PouwNode.read_file_contents: CID not found in the archive.".to_owned(),
        ))
    }

    async fn load_docker_image(&self, problem: &Link) -> Result<String, PouwError> {
        info!("PouwNode.load_docker_image: Loading model...");

        let model_cid = &problem.Cid.cid;
        let model_name = &problem.Name;
        trace!(
            "PouwNode.load_docker_image: Model file: {} {}",
            model_name,
            model_cid
        );

        trace!("PouwNode.load_docker_image: Fetching model...");
        match self.fetch_model_data(model_cid.to_string()).await {
            Ok(()) => {}
            Err(e) => match e {
                PouwError::InvalidProblem(_) => {
                    return Err(PouwError::InvalidProblem("".to_owned()));
                }
                _ => {
                    let message = format!(
                        "PouwNode.load_docker_image: Error while fetching model data: {:?}",
                        e
                    );
                    return Err(PouwError::InternalError(message));
                }
            },
        }

        trace!("PouwNode.load_docker_image: Loading docker image...");
        let image_id = match self.import_model_image(model_cid.to_string()).await {
            Ok(image_id) => image_id,
            Err(e) => return Err(PouwError::InternalError(e.to_string())),
        };

        trace!(
            "PouwNode.load_docker_image: Retagging loaded image {}...",
            image_id
        );
        match self.retag_image(&image_id, model_cid.to_string()).await {
            Ok(()) => (),
            Err(e) => return Err(PouwError::InternalError(e.to_string())),
        };

        info!("PouwNode.load_docker_image: Docker image fetched, loaded and retagged successfully: {}", model_cid);
        Ok(model_cid.to_string())
    }

    async fn fetch_model_data(&self, model_cid: String) -> Result<(), PouwError> {
        debug!("PouwNode.fetch_model_data: Fetching model data from IPFS...");
        let response = match self.get_data_from_ipfs(&model_cid).await {
            Ok(response) if response.status() == StatusCode::OK => response,
            Ok(response) => {
                let status = response.status();
                return Err(PouwError::InvalidProblem(format!(
                    "Failed to fetch model data with status: {}",
                    status
                )));
            }
            Err(e) => {
                return Err(PouwError::InternalError(format!(
                    "Network error while fetching model data: {}",
                    e
                )))
            }
        };

        trace!("PouwNode.fetch_model_data: Creating new file...");
        let temp_model_path = format!("/problems/{}", model_cid);
        let mut file = match File::create(&temp_model_path).await {
            Ok(file) => file,
            Err(e) => {
                return Err(PouwError::InternalError(format!(
                    "Failed to create file: {}",
                    e
                )))
            }
        };

        trace!("PouwNode.fetch_model_data: Opening byte stream...");
        let mut stream = response.bytes_stream();

        trace!("PouwNode.fetch_model_data: Writing chunks...");
        while let Some(chunk_result) = stream.next().await {
            let chunk = match chunk_result {
                Ok(c) => c,
                Err(e) => {
                    return Err(PouwError::InternalError(format!(
                        "Error reading chunk from response: {}",
                        e
                    )))
                }
            };
            if let Err(e) = file.write_all(&chunk).await {
                return Err(PouwError::InternalError(format!(
                    "Failed to write to file: {}",
                    e
                )));
            }
        }
        trace!(
            "PouwNode.fetch_model_data: Byte stream has been saved to: {}",
            temp_model_path
        );

        trace!("PouwNode.fetch_model_data: Opening the file...");
        let mut file = match File::open(&temp_model_path).await {
            Ok(f) => f,
            Err(e) => {
                return Err(PouwError::InternalError(format!(
                    "Failed to open file: {}",
                    e
                )))
            }
        };

        trace!("PouwNode.fetch_model_data: Reading contents...");
        let mut contents = Vec::new();
        if let Err(e) = file.read_to_end(&mut contents).await {
            return Err(PouwError::InternalError(format!(
                "Failed to read file contents: {}",
                e
            )));
        }
        let cursor = Cursor::new(contents);

        trace!("PouwNode.fetch_model_data: Extracting archive...");
        let out_path = PathBuf::from("/problems");
        let mut archive = Archive::new(cursor);
        if let Err(e) = archive.unpack(&out_path) {
            return Err(PouwError::InternalError(format!(
                "Failed to unpack archive: {}",
                e
            )));
        }

        trace!(
            "PouwNode.fetch_model_data: File has been saved to {}",
            format!("/problems/{}", model_cid)
        );
        Ok(())
    }

    async fn import_model_image(&self, model_cid: String) -> Result<String, shiplift::Error> {
        debug!("PouwNode.import_model_image: Importing Docker image of model...");

        let tarball_path = format!("/problems/{}", model_cid);
        let file = std::fs::File::open(tarball_path).expect("Unable to open file");
        let reader = Box::from(file);

        let mut image_id = String::new();
        let mut stream = self.docker.images().import(reader);

        while let Some(import_result) = stream.next().await {
            match import_result {
                Ok(output) => {
                    if let Some(stream_value) = output.as_object().and_then(|obj| obj.get("stream"))
                    {
                        if let Some(stream_str) = stream_value.as_str() {
                            if stream_str.starts_with("Loaded image:") {
                                image_id = stream_str
                                    .trim_start_matches("Loaded image: ")
                                    .trim_end_matches('\n')
                                    .to_string();
                            }
                        }
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(image_id)
    }

    async fn retag_image(
        &self,
        existing_image_id: &str,
        cid: String,
    ) -> Result<(), shiplift::errors::Error> {
        debug!("PouwNode.retag_image: Retagging image...");

        let tag_opts = TagOptions::builder().repo("pouw_problem").tag(&cid).build();

        let image = Image::new(&self.docker, existing_image_id);
        image.tag(&tag_opts).await
    }

    async fn train(
        &mut self,
        model_cid: &String,
        hyperparameters: &String,
        interrupt: &Arc<AtomicBool>,
    ) -> Result<f64, PouwError> {
        debug!("PouwNode.train: Training...");

        let name = format!("pouw_problem:{}", model_cid.clone());

        let docker = self.docker.clone();
        let container_options = ContainerOptions::builder(&name)
            .volumes(vec!["/var/run/docker.sock:/var/run/docker.sock"])
            .cmd(vec!["train", &hyperparameters])
            .build();
        let container = docker
            .containers()
            .create(&container_options)
            .await
            .map_err(|e| {
                PouwError::InternalError(format!(
                    "PouwNode.train: Failed to create container: {}",
                    e
                ))
            })?;
        trace!("PouwNode.train: Created: {}", &container.id);

        let container = docker.containers().get(&container.id);
        container.start().await.map_err(|e| {
            PouwError::InternalError(format!("PouwNode.train: Failed to start container: {}", e))
        })?;

        loop {
            match self.handle_updates(interrupt).await {
                Ok(()) => {}
                Err(PouwError::CommitingBlock(block_id)) => {
                    let _ = container.kill(Some("SIGTERM")).await;
                    match self
                        .capture_training_output(&container, model_cid, Some("stopped_by_winner"))
                        .await
                    {
                        Ok(Some(metric)) => {
                            info!(
                                "PouwNode.train: Captured interrupted training output for slot {} with metric {}.",
                                self.node_slot,
                                metric
                            );
                        }
                        Ok(None) => {
                            info!("PouwNode.train: No partial training output was available after winner commit.");
                        }
                        Err(e) => {
                            warn!(
                                "PouwNode.train: Failed to capture interrupted training output: {}",
                                e
                            );
                        }
                    }
                    return Err(PouwError::CommitingBlock(block_id));
                }
                Err(PouwError::TimerInterrupt(message)) => {
                    let _ = container.kill(Some("SIGKILL")).await;
                    return Err(PouwError::TimerInterrupt(message));
                }
                Err(PouwError::ShutDown()) => {
                    let _ = container.kill(Some("SIGKILL")).await;
                    return Err(PouwError::ShutDown());
                }
                Err(e) => {
                    let _ = container.kill(Some("SIGKILL")).await;
                    return Err(e);
                }
            }

            let details = container.inspect().await.map_err(|e| {
                PouwError::InternalError(format!(
                    "PouwNode.train: Failed to inspect container: {}",
                    e
                ))
            })?;
            if !details.state.running {
                if details.state.exit_code != 0 {
                    return Err(PouwError::InternalError(format!(
                        "PouwNode.train: Container exited with code {}.",
                        details.state.exit_code
                    )));
                }
                break;
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        trace!("PouwNode.train: Container finished.");
        if let Some(number) = self
            .capture_training_output(&container, model_cid, None)
            .await?
        {
            if self.commit_requested || self.awaiting_commit {
                info!("PouwNode.train: Local training output was saved, but another threshold-satisfying candidate is already committing.");
                self.wait_for_commit_update(interrupt).await?;
            }
            return Ok(number);
        }

        Err(PouwError::InternalError(
            "training_output.txt not found in the archive.".to_owned(),
        ))
    }

    async fn capture_training_output(
        &self,
        container: &Container<'_>,
        model_cid: &String,
        stop_reason: Option<&str>,
    ) -> Result<Option<f64>, PouwError> {
        trace!("PouwNode.capture_training_output: Copying training outputs from container...");
        let stream = container.copy_from(Path::new("/train_output"));

        let file_path = format!("/train_output/{}-slot-{}", model_cid, self.node_slot);
        self.save_stream_to_file(stream, &file_path)
            .await
            .map_err(|e| {
                PouwError::InternalError(format!(
                    "PouwNode.capture_training_output: Failed to write training archive: {}",
                    e
                ))
            })?;

        let local_output_path = format!("/train_output/local/{}", model_cid);
        let _ = fs::remove_dir_all(&local_output_path);
        fs::create_dir_all(&local_output_path).map_err(|e| {
            PouwError::InternalError(format!(
                "PouwNode.capture_training_output: Failed to create local output dir: {}",
                e
            ))
        })?;

        let file = fs::File::open(&file_path).map_err(|e| {
            PouwError::InternalError(format!(
                "PouwNode.capture_training_output: Failed to open training archive: {}",
                e
            ))
        })?;
        let reader = std::io::BufReader::new(file);
        let mut archive = Archive::new(reader);
        archive.unpack(&local_output_path).map_err(|e| {
            PouwError::InternalError(format!(
                "PouwNode.capture_training_output: Failed to unpack local output: {}",
                e
            ))
        })?;

        if let Some(reason) = stop_reason {
            if let Err(e) = self.mark_training_output_stopped(&local_output_path, reason) {
                warn!(
                    "PouwNode.capture_training_output: Failed to mark interrupted metrics: {}",
                    e
                );
            }
        }

        let file = fs::File::open(&file_path).map_err(|e| {
            PouwError::InternalError(format!(
                "PouwNode.capture_training_output: Failed to reopen training archive: {}",
                e
            ))
        })?;
        let reader = std::io::BufReader::new(file);
        let mut archive = Archive::new(reader);

        let float_re = Regex::new(r"^\s*([+-]?\d*\.?\d+)\s*$").map_err(|e| {
            PouwError::InternalError(format!(
                "PouwNode.capture_training_output: Invalid metric regex: {}",
                e
            ))
        })?;
        let mut contents = String::new();
        let entries = archive.entries().map_err(|e| {
            PouwError::InternalError(format!(
                "PouwNode.capture_training_output: Failed to read archive entries: {}",
                e
            ))
        })?;
        for entry in entries {
            let mut entry = entry.map_err(|e| {
                PouwError::InternalError(format!(
                    "PouwNode.capture_training_output: Failed to read archive entry: {}",
                    e
                ))
            })?;
            let path = entry.path().map_err(|e| {
                PouwError::InternalError(format!(
                    "PouwNode.capture_training_output: Failed to read archive path: {}",
                    e
                ))
            })?;
            if path.ends_with("training_output.txt") {
                entry.read_to_string(&mut contents).map_err(|e| {
                    PouwError::InternalError(format!(
                        "PouwNode.capture_training_output: Failed to read training output: {}",
                        e
                    ))
                })?;
                if let Some(caps) = float_re.captures(&contents) {
                    let number: f64 = caps[1].parse().map_err(|e| {
                        PouwError::InternalError(format!(
                            "PouwNode.capture_training_output: Failed to parse metric: {}",
                            e
                        ))
                    })?;
                    trace!("Valid floating-point number found: {}", number);
                    return Ok(Some(number));
                } else {
                    error!("Contents are not a valid floating-point number.");
                    return Err(PouwError::InternalError(
                        "Contents are not a valid floating-point number.".to_owned(),
                    ));
                }
            }
        }

        Ok(None)
    }

    fn mark_training_output_stopped(
        &self,
        local_output_path: &str,
        reason: &str,
    ) -> io::Result<()> {
        let metrics_path = Path::new(local_output_path)
            .join("train_output")
            .join("metrics.json");
        if !metrics_path.exists() {
            return Ok(());
        }

        let mut metrics: Value = serde_json::from_str(&fs::read_to_string(&metrics_path)?)
            .map_err(|e| io::Error::new(ErrorKind::Other, e.to_string()))?;
        if let Value::Object(ref mut object) = metrics {
            object.insert("stop_reason".to_string(), json!(reason));
            object.insert(
                "stopped_by_winner".to_string(),
                json!(reason == "stopped_by_winner"),
            );
            object.insert("interrupted_by_consensus".to_string(), json!(true));
            if let Some(metric_curve_len) = object
                .get("metric_curve")
                .and_then(|value| value.as_array())
                .map(|metric_curve| metric_curve.len())
            {
                object.insert("epochs".to_string(), json!(metric_curve_len));
                object.insert("stopped_epoch".to_string(), json!(metric_curve_len));
            }
        }
        let updated_metrics = serde_json::to_string_pretty(&metrics)
            .map_err(|e| io::Error::new(ErrorKind::Other, e.to_string()))?;
        fs::write(&metrics_path, updated_metrics)?;
        Ok(())
    }

    async fn wait_for_commit_update(
        &mut self,
        interrupt: &Arc<AtomicBool>,
    ) -> Result<(), PouwError> {
        loop {
            match self.handle_updates(interrupt).await {
                Ok(()) => tokio::time::sleep(Duration::from_millis(50)).await,
                Err(PouwError::CommitingBlock(block_id)) => {
                    return Err(PouwError::CommitingBlock(block_id))
                }
                Err(PouwError::TimerInterrupt(message)) => {
                    return Err(PouwError::TimerInterrupt(message))
                }
                Err(PouwError::ShutDown()) => return Err(PouwError::ShutDown()),
                Err(e) => return Err(e),
            }
        }
    }

    async fn save_stream_to_file<S>(&self, stream: S, file_path: &str) -> io::Result<()>
    where
        S: futures::stream::Stream<Item = Result<Vec<u8>, shiplift::errors::Error>>,
    {
        let mut file = File::create(file_path).await?;

        futures::pin_mut!(stream);
        while let Some(chunk) = stream.next().await {
            let data = chunk.map_err(|err| io::Error::new(ErrorKind::Other, err.to_string()))?;
            file.write_all(&data).await?;
        }

        file.flush().await?;
        Ok(())
    }
}
