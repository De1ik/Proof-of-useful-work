//! Initial configuration for a PoUW node.

use crate::timing::retry_until_ok;
use sawtooth_sdk::consensus::{engine::BlockId, service::Service};
use serde::Serialize;
use std::collections::HashMap;
use std::time::Duration;

/// Contains the initial configuration loaded from on-chain settings and local configuration.
/// All settings are optional (defaults used in their absence).
#[derive(Debug, Serialize)]
pub struct PoUWConfig {
    /// How long to wait for an update to arrive from the validator
    pub update_recv_timeout: Duration,

    /// The base time to use for retrying with exponential backoff
    pub exponential_retry_base: Duration,

    /// The maximum time for retrying with exponential backoff
    pub exponential_retry_max: Duration,

    /// How large the PouwLog is allowed to get before being pruned
    pub max_log_size: u64,

    /// Number of attempts before a problem is marked as invalid
    pub retry_attempts: u32,

    /// Number of distinct node candidates to compare before committing a winner
    pub expected_candidates: usize,

    /// How long to wait for a problem solution
    pub timer_interval: Duration,

    /// Proof of Work difficulty for finding nonce value
    pub pow_difficulty: usize,
}

impl PoUWConfig {
    /// Load configuration from on-chain Sawtooth settings.
    pub fn load_settings(&mut self, block_id: BlockId, validator: &mut dyn Service) {
        debug!("Getting on-chain settings for config.");
        let settings: HashMap<String, String> = retry_until_ok(
            self.exponential_retry_base,
            self.exponential_retry_max,
            || {
                validator.get_settings(
                    block_id.clone(),
                    vec![
                        String::from("sawtooth.consensus.pouw.retry_attempts"),
                        String::from("sawtooth.consensus.pouw.expected_candidates"),
                        String::from("sawtooth.consensus.pouw.timer_interval"),
                        String::from("sawtooth.consensus.pouw.pow_difficulty"),
                    ],
                )
            },
        );

        merge_setting_if_set(
            &settings,
            &mut self.retry_attempts,
            "sawtooth.consensus.pouw.retry_attempts",
        );

        merge_setting_if_set(
            &settings,
            &mut self.expected_candidates,
            "sawtooth.consensus.pouw.expected_candidates",
        );

        merge_secs_setting_if_set(
            &settings,
            &mut self.timer_interval,
            "sawtooth.consensus.pouw.timer_interval",
        );

        merge_setting_if_set(
            &settings,
            &mut self.pow_difficulty,
            "sawtooth.consensus.pouw.pow_difficulty",
        );
    }
}

impl Default for PoUWConfig {
    fn default() -> Self {
        PoUWConfig {
            update_recv_timeout: Duration::from_millis(10),
            exponential_retry_base: Duration::from_millis(100),
            exponential_retry_max: Duration::from_millis(60000),
            max_log_size: 10000,
            retry_attempts: 3,
            expected_candidates: 1,
            timer_interval: Duration::from_secs(600),
            pow_difficulty: 2,
        }
    }
}

fn merge_setting_if_set<T: ::std::str::FromStr>(
    settings_map: &HashMap<String, String>,
    setting_field: &mut T,
    setting_key: &str,
) {
    merge_setting_if_set_and_map(settings_map, setting_field, setting_key, |setting| setting)
}

fn merge_setting_if_set_and_map<U, F, T>(
    settings_map: &HashMap<String, String>,
    setting_field: &mut U,
    setting_key: &str,
    map: F,
) where
    F: Fn(T) -> U,
    T: ::std::str::FromStr,
{
    if let Some(setting) = settings_map.get(setting_key) {
        if let Ok(setting_value) = setting.parse() {
            *setting_field = map(setting_value);
        }
    }
}

fn merge_secs_setting_if_set(
    settings_map: &HashMap<String, String>,
    setting_field: &mut Duration,
    setting_key: &str,
) {
    merge_setting_if_set_and_map(
        settings_map,
        setting_field,
        setting_key,
        Duration::from_secs,
    )
}
