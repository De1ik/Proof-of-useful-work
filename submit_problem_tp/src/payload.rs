use std::{error::Error, f64::consts::E};

use cfg_if::cfg_if;
use hex::decode;
use serde::{Deserialize, Serialize};
use serde_json::{self, Value};
use sha2::{Digest, Sha256, Sha512};
use reqwest::blocking::Client;
use crate::handler;
use std::io::{Error as IOError, ErrorKind};


cfg_if! {
    if #[cfg(target_arch = "wasm32")] {
        use sabre_sdk::ApplyError;
    } else {
        use sawtooth_sdk::processor::handler::ApplyError;
    }
}


pub struct ProblemPayload {
    pub problem_cid: String,
    pub reward: f64,
    pub url: String,
}


impl ProblemPayload {
    // payload_data is a utf-8 encoded string
    pub fn new(payload_data: &[u8]) -> Result<Self, ApplyError> {
        let payload_string = match std::str::from_utf8(payload_data) {
            Ok(s) => s,
            Err(_) => return Err(ApplyError::InvalidTransaction(String::from("Invalid payload serialization.",)))
        };
        let items: Vec<&str> = payload_string.split(',').collect();

        if items.len() != 3 {
            return Err(ApplyError::InvalidTransaction(String::from("Payload must have exactly 3 items.")));
        }

        let (problem_cid, reward_str, url) = (items[0], items[1], items[2]);

        if problem_cid.is_empty() {
            return Err(ApplyError::InvalidTransaction(String::from("Problem cid is required.")));
        }

        match check_problem_pool(url, problem_cid.to_owned()) {
            Ok(()) => 42,
            Err(ApplyError::InternalError(e)) => 42,
            Err(ApplyError::InvalidTransaction(e)) => return Err(ApplyError::InvalidTransaction(String::from("Problem has already been uploaded.")))
        };

        let dag_str = match Self::retrieve_problem_dag(problem_cid) {
            Ok(dag_str) => dag_str,
            Err(e) => return Err(ApplyError::InvalidTransaction(String::from("Could not retrieve problem dag.")))
        };

        let dag: handler::Dag = match serde_json::from_str(dag_str.as_str()) {
            Ok(dag) => dag,
            Err(_) => return Err(ApplyError::InvalidTransaction(String::from("Problem dag has invalid form.")))
        };
        let file_count = dag.links.iter().count();

        // If there are not exactly two files, return an error
        if file_count != 3 {
            return Err(ApplyError::InvalidTransaction(String::from("Directory does not contain exactly three files.",)));
        }
        
        // Extract the file names from links
        let json_files = dag.links.iter().filter(|link| link.Name.ends_with(".json")).count();
        let tar_files = dag.links.iter().filter(|link| link.Name.ends_with(".tar.gz")).count();
        let txt_files = dag.links.iter().filter(|link| link.Name.ends_with(".txt")).count();
    
        // Check if there is exactly one json file and one tar file
        if json_files == 1 && tar_files == 1 && txt_files == 1 {
            trace!("The data contains exactly one .json file, one .tar.gz file and one .txt file.");
        } else {
            return Err(ApplyError::InvalidTransaction(String::from("Either .tar.gz or .json or .txt file were not found.")));
        }

        if reward_str.is_empty() {
            return Err(ApplyError::InvalidTransaction(String::from("Reward is required.")));
        }
        let reward: f64 = match reward_str.parse() {
            Ok(reward) => reward,
            Err(_) => return Err(ApplyError::InvalidTransaction(String::from("Reward is not a number.")))
        };

        let expected_reward = match Self::calculate_reward_for_data(problem_cid, url) {
            Ok(reward) => reward,
            Err(e) => return Err(ApplyError::InvalidTransaction(e.to_string()))
        };

        if reward <= expected_reward {
            return Err(ApplyError::InvalidTransaction(format!("Reward is not correct, minimal expected reward: {:.4}", expected_reward)))
        }


        let payload = ProblemPayload {
            problem_cid: problem_cid.to_string(),
            reward: reward,
            url: url.to_string()
        };

        Ok(payload)
    }
    

    pub fn get_cid(&self) -> String {
        self.problem_cid.clone()
    }


    pub fn get_reward(&self) -> f64 {
        self.reward.clone()
    }


    pub fn get_url(&self) -> String {
        self.url.clone()
    }


    fn retrieve_problem_dag(dag_cid: &str) -> Result<String, reqwest::Error> {
        let ipfs_api = std::env::var("IPFS_API").unwrap_or_else(|_| "http://172.17.0.1:5001".to_string());
        let url = format!("{}/api/v0/dag/get?arg={}", ipfs_api, dag_cid);
    
        let client = Client::new();
        let response = client.post(&url)
            .send()?
            .error_for_status()?;
    
        let body = response.text()?; 
        Ok(body)
    }   

    pub fn get_size_of_dag(dag_cid: &str) -> Result<f64, Box<dyn Error>> {
        let ipfs_api = std::env::var("IPFS_API").unwrap_or_else(|_| "http://172.17.0.1:5001".to_string());
        let url = format!("{}/api/v0/dag/stat?arg={}&progress=false", ipfs_api, dag_cid);
    
        let client = Client::new();
        let response = client
            .post(&url)
            .send()?
            .error_for_status()?;
    
        let body = response.text()?;
        let dag_stats: serde_json::Value = serde_json::from_str(&body)?;
        let size = dag_stats["Size"]
            .as_f64()
            .or_else(|| dag_stats["TotalSize"].as_f64())
            .or_else(|| dag_stats["DagStats"][0]["Size"].as_f64());

        if let Some(size) = size {
            Ok(size)
        } else {
            Err(Box::new(ApplyError::InternalError(format!(
                "Unable to find out the size of data from IPFS dag/stat response: {}",
                body
            ))))
        }
    
    }
    
    fn calculate_reward_for_data(dag_cid: &str, url: &str) -> Result<f64, ApplyError> {
        let reward_per_gb: f64 = match get_reward_per_gb(url) {
            Ok(reward) => reward,
            Err(e) => return Err(ApplyError::InternalError(format!("Unable to find out reward per GB: {}", e)))
        };
    
        let size_in_bytes = match Self::get_size_of_dag(dag_cid) {
            Ok(size) => size,
            Err(e) => return Err(ApplyError::InternalError(format!("Unable to find out the size of DAG: {}", e))),
        };
    
        let size_in_gb = size_in_bytes / 1_073_741_824 as f64; // 1024^3
    
        let total_reward = size_in_gb * reward_per_gb;
    
        Ok(total_reward)
    }

}


pub fn get_reward_per_gb(url: &str) -> Result<f64, Box<dyn Error>> {
    let address = "000000a87cb5eafdcca6a8c983c585ac3c40d92bd409220d9b5a647696fff84f26472a";
    let message = "Failed to fetch the reward per GB.";
    let start_index = 4 + "sawtooth.consensus.pouw.reward".len() + 2;

    let client = Client::new();
    let url = format!("{}/state/{}", url, address);

    let res = client.get(&url)
                    .send()?
                    .error_for_status()?;

    let res_body = res.text()?;
    let value: Value = serde_json::from_str(&res_body)?;

    let mut bytes = vec![];
    if let Some(data) = value["data"].as_str() {
        bytes = match base64::decode(data) {
            Ok(bytes) => bytes,
            Err(_) =>{
                return Err(Box::new(IOError::new(ErrorKind::NotFound, message)))
            } 
        };
    } else {
        return Err(Box::new(IOError::new(ErrorKind::NotFound, message)))
    };

    let decoded = match String::from_utf8(bytes) {
        Ok(decoded) => decoded,
        Err(_) => {
            return Err(Box::new(IOError::new(ErrorKind::NotFound, message)))
        }
    };

    if decoded.len() > start_index {
        let number_str = &decoded[start_index..];
        match number_str.parse::<f64>() {
            Ok(num) => {
                return Ok(num)
            },
            Err(_) => {
                return Err(Box::new(IOError::new(ErrorKind::NotFound, "message")))
            }
        }
    } else {
        return Err(Box::new(IOError::new(ErrorKind::NotFound, message)));
    }
    
}


pub fn check_problem_pool(url: &str, problem_cid: String) -> Result<(), ApplyError> {
    let address = handler::get_state_address();

    let client = Client::new();
    let url = format!("{}/state/{}", url, address);

    let res_body = client
        .get(&url)
        .send()
        .map_err(|_| ApplyError::InternalError(String::from("Could not retrieve on-chain data.")))?
        .text()
        .map_err(|_| ApplyError::InternalError(String::from("Failed to read response body.")))?;

    let value: serde_json::Value = serde_json::from_str(&res_body)
        .map_err(|_| ApplyError::InternalError(String::from("Failed to parse JSON from response.")))?;

    if let Some(data) = value["data"].as_str() {
        let bytes = base64::decode(data)
            .map_err(|_| ApplyError::InternalError(String::from("Failed to decode base64 data.")))?;
        let cid = String::from_utf8(bytes)
            .map_err(|_| ApplyError::InternalError(String::from("UTF-8 conversion failed.")))?;
        
        match handler::retrieve_dag(&cid) {
            Ok(dag) => {
                // Check if the problem CID is already present
                if dag.links.iter().any(|link| link.Cid.cid == problem_cid) {
                    Err(ApplyError::InvalidTransaction(String::from("Problem has already been submitted.")))
                } else {
                    trace!("Problem CID not found in DAG.");
                    Ok(())
                }
            },
            Err(_) => {
                Err(ApplyError::InternalError(String::from("Failed to retrieve DAG.")))
            }
        }
    } else {
        Ok(())
    }
    
}
