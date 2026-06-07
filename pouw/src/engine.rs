//! Entry point for the consensus algorithm, including the main event loop.
use crate::config::PoUWConfig;
use crate::error::PouwError;
use crate::node::PouwNode;
use sawtooth_sdk::consensus::engine::{Error, Update};
use sawtooth_sdk::consensus::{engine::*, service::Service};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

pub struct PouwEngine {
    config: PoUWConfig,
}

impl PouwEngine {
    pub fn new(config: PoUWConfig) -> Self {
        PouwEngine { config }
    }
}

impl Engine for PouwEngine {
    fn start(
        &mut self,
        receiver: Receiver<Update>,
        mut service: Box<dyn Service>,
        startup_state: StartupState,
    ) -> Result<(), Error> {
        debug!("Starting PoUW engine...");
        debug!("Startup state received from validator.");
        info!(
            " - Chain head: {:?}",
            hex::encode(&startup_state.chain_head.block_id)
        );
        info!(" - Peers:      {:?}", startup_state.peers);

        let StartupState {
            chain_head,
            peers: _,
            local_peer_info: _,
        } = startup_state;

        self.config
            .load_settings(chain_head.block_id.clone(), &mut *service);
        debug!("PoUW on-chain config loaded.");
        info!(
            " - exponential_retry_base: {:?}",
            self.config.exponential_retry_base
        );
        info!(
            " - exponential_retry_max:  {:?}",
            self.config.exponential_retry_max
        );
        info!(
            " - update_recv_timeout:    {:?}",
            self.config.update_recv_timeout
        );
        info!(" - max_log_size:           {:?}", self.config.max_log_size);
        info!(
            " - retry_attempts:         {:?}",
            self.config.retry_attempts
        );
        info!(
            " - expected_candidates:    {:?}",
            self.config.expected_candidates
        );
        info!(
            " - pow_difficulty:         {:?}",
            self.config.pow_difficulty
        );
        info!(
            " - timer_interval:         {:?}",
            self.config.timer_interval
        );

        let mut node = PouwNode::new(&self.config, chain_head, service, receiver);
        info!("PoUW node started successfully.");

        let rt = Runtime::new().unwrap();

        rt.block_on(async {
            let mut invalid_problems = vec![];
            let mut pow = false;
            let duration = self.config.timer_interval;

            loop {
                let mut attempt: u32 = 0;
                let (tx, rx) = oneshot::channel::<()>();
                
                let interrup: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
                let interrup_t = interrup.clone();

                tokio::spawn(async move {
                    debug!("PouwEngine: Timer started.");
                    
                    tokio::select! {
                        _ = tokio::time::sleep(duration) => {
                            interrup_t.load(Ordering::Relaxed);
                            interrup_t.store(true, Ordering::Relaxed);
                        }
                        _ = rx => {
                            debug!("PouwEngine: Timer cancelled.")
                        }
                    }
                });
                
                match node.try_publish(&mut pow, &mut invalid_problems, &interrup).await {
                    Ok(()) => {
                        let _ = tx.send(());
                        info!("PouwEngine: Publishing finished.");
                        continue
                    },
                    Err(PouwError::CommitingBlock(block_id)) => {
                        let commit_result = node.on_block_commit(block_id).await;
                        info!("PouwEngine: Commit result: {:?}", commit_result);
                    },
                    Err(PouwError::TimerInterrupt(_)) => {
                        info!("PouwEngine: PouwError::TimerInterrupt");
                        while attempt < self.config.retry_attempts {
                            match node.try_commit(&attempt).await {
                                Ok(block_id) => {
                                    info!("PouwEngine: Competition timer expired; committing best available candidate.");
                                    let _commit_result = node.request_commit(block_id);
                                    attempt = 0;
                                    break
                                },
                                Err(PouwError::InvalidProblem(cid)) if attempt >= node.retry_attempts => {
                                    info!("PouwEngine: No solution found, invalid problem / no problems available.");
                                    println!("ADDING {} TO INVALID PROBLEMS,", cid);
                                    invalid_problems.push(cid);
                                    attempt = 0;
                                    let _ = tx.send(());
                                    break
                                },
                                Err(_) => {
                                    error!("PouwEngine: Unexpected error while trying to commit...");
                                    attempt += 1;
                                    tokio::time::sleep(Duration::from_secs(10)).await;
                                }
                            } 
                        }
                    },
                    Err(PouwError::ShutDown()) => break,
                    Err(_) =>  {
                        error!("PouwEngine: An error occurred...");
                        continue
                    }, 
                }          
            }
        });

        Ok(())
    }

    fn version(&self) -> String {
        "1.0".into()
    }

    fn name(&self) -> String {
        "pouw".into()
    }

    fn additional_protocols(&self) -> Vec<(String, String)> {
        vec![]
    }
}
