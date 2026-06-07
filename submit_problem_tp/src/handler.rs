use std::{collections::HashSet, error::Error};
use reqwest::blocking::{Client, multipart};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sawtooth_sdk::processor::handler::ApplyError;
use sha2::{Digest, Sha512};
use cfg_if::cfg_if;
use crate::payload::ProblemPayload;
use std::fs;


cfg_if! {
    if #[cfg(target_arch = "wasm32")] {
        use sabre_sdk::{ApplyError, TpProcessRequest, TransactionContext, TransactionHandler};
    } else {
        use sawtooth_sdk::messages::processor::TpProcessRequest;
        use sawtooth_sdk::processor::handler::{TransactionContext, TransactionHandler};
    }
}

pub struct SubmitProblemTransactionHandler {
    family_name: String,
    family_versions: Vec<String>,
    namespaces: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Dag {
    pub data: String,
    pub links: Vec<Link>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Link {
    pub Name: String,
    pub Size: usize,
    pub Cid: Cid,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Cid {
    #[serde(rename = "/")]
    pub cid: String,
}


#[derive(Serialize, Deserialize, Debug)]
struct Solution {
    solution: String,
    problem: String,
    hyperparams: String,
    metric: f64,
    #[serde(default)]
    objective: String,
    #[serde(default)]
    node_slot: usize,
    valid: bool,
    valid_solutions: Vec<String>, 
    invalid_problems: Vec<String>
}

impl SubmitProblemTransactionHandler {
    pub fn new() -> SubmitProblemTransactionHandler {
        SubmitProblemTransactionHandler {
            family_name: "submit-problem".to_string(),
            family_versions: vec!["1.0".to_string()],
            namespaces: vec![Self::get_namespace_prefix()],  
        }
    }

    pub fn get_namespace_prefix() -> String {
        let digest = hex::encode(Sha512::digest(b"submit-problem"));
        let namespace = &digest[..6];
        namespace.to_string()
    }
}

impl Default for SubmitProblemTransactionHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl TransactionHandler for SubmitProblemTransactionHandler {
    fn family_name(&self) -> String {
        self.family_name.clone()
    }

    fn family_versions(&self) -> Vec<String> {
        self.family_versions.clone()
    }

    fn namespaces(&self) -> Vec<String> {
        self.namespaces.clone()
    }

    fn apply(
        &self,
        request: &TpProcessRequest,
        context: &mut dyn TransactionContext,
    ) -> Result<(), ApplyError> {
        info!("SUBMIT PROBLEM TRANSACTION PROCESSOR APPLY.");
        let payload = ProblemPayload::new(request.get_payload())?;

        info!(
            "Payload: {} {} {}",
            payload.get_cid(),
            payload.get_reward(),
            payload.get_url()
        );
        
        info!("Calculating state address...");
        let address = get_state_address();
        info!("State address: {}", address);

        info!("Getting data from state address...");
        let mut dag = get_dag_from_state_entry(context, &address).unwrap();

        let url = payload.get_url() + "/blocks?limit=1";
        let json_data = fetch_latest_block(&url).unwrap();

        let decoded_string = decode_response(&json_data).unwrap();
        info!("Decoded string from last commited block: {}", decoded_string);

        if decoded_string == "Genesis" {
            info!("Last commited block was a genesis block.");
        } else {
            let block_payload: Solution = match serde_json::from_str(&decoded_string) {
                Ok(block_payload)  => {
                    info!("Block payload: {:?}", block_payload);
                    block_payload
                },
                Err(e) =>  {
                    return Err(ApplyError::InternalError(format!("Block payload invalid: {}", e)))
                }
            };

            let mut cids_to_remove: Vec<String> = block_payload.invalid_problems;
            if block_payload.problem != "PoW" {
                cids_to_remove.push(block_payload.problem);
            }

            remove_links_from_dag(&mut dag, &cids_to_remove);
        }

        let new_dag_cid = create_new_dag(&mut dag, &payload.get_cid()).unwrap();
        context.set_state_entry(address.to_string(), new_dag_cid.into())?;

        info!("SUBMIT PROBLEM TRANSACTION PROCESSOR APPLY --- FINISHED.");
        Ok(())
    }

}


pub fn get_state_address() -> String {
    let digest = hex::encode(Sha512::digest(b"submit-problem"));
    let namespace = &digest[..6];
    let address = namespace.to_string() + &digest[digest.len() - 64..].to_string();

    address
}

pub fn get_dag_from_state_entry(context: &mut dyn TransactionContext, address: &str) -> Result<Dag, ApplyError> {
    let state_address_data = match context.get_state_entry(address) {
        Ok(state_address_data) => state_address_data,
        Err(e) => return Err(ApplyError::InternalError(format!("Failed to get state entry: {:?}", e))),
    };

    if let Some(state_address_data) = state_address_data {
        match String::from_utf8(state_address_data) {
            Ok(cid) => {
                match retrieve_dag(&cid) {
                    Ok(dag) => return Ok(dag),
                    Err(e) => return Err(ApplyError::InternalError(format!("Error retrieving problems DAG: {}", e)))
                }
            },
            Err(e) => return Err(ApplyError::InternalError(format!("Failed to decode state data as UTF-8: {}", e)))
        }
    } else {
        let dag = Dag {
            data: "CAE=".to_owned(),
            links: vec![],
        };
        return Ok(dag)
    };
}


pub fn retrieve_dag(dag_cid: &str) -> Result<Dag, Box<dyn Error>> {
    let ipfs_api = std::env::var("IPFS_API").unwrap_or_else(|_| "http://172.17.0.1:5001".to_string());
    let url = format!("{}/api/v0/dag/get?arg={}", ipfs_api, dag_cid);

    let client = Client::new();
    let response = client.post(&url)
        .send()?
        .error_for_status()?;

    let body = response.text()?; 
    let dag: Dag = serde_json::from_str(&body)?;
    Ok(dag)
}


fn fetch_latest_block(url: &str) -> Result<Value, ApplyError> {
    let client = Client::new();
    let response = client.get(url)
        .send()
        .map_err(|_| ApplyError::InternalError(String::from("Failed to send request for the lastest blcok.")))?;

    if response.status().is_success() {
        response.json::<Value>()
            .map_err(|_| ApplyError::InternalError(String::from("Failed to parse JSON response of the latest block.")))
    } else {
        Err(ApplyError::InternalError(format!("Request for the latest block failed with status: {}", response.status())))
    }
}


fn decode_response(json_data: &Value) -> Result<String, ApplyError> {
    if let Some(header_payload) = json_data["data"][0]["header"]["consensus"].as_str() {
        match base64::decode(header_payload) {
            Ok(bytes) => {
                match String::from_utf8(bytes) {
                    Ok(decoded_string) => Ok(decoded_string),
                    Err(e) => Err(ApplyError::InternalError(format!("Failed to convert bytes to string: {}", e))),
                }
            },
            Err(e) => Err(ApplyError::InternalError(format!("Error decoding Base64: {}", e))),
        }
    } else {
        Err(ApplyError::InternalError(format!("Failed to find or extract base64 string from JSON.")))
    }
}


fn create_new_dag(dag: &mut Dag, new_problem_cid: &str) -> Result<String, Box<dyn std::error::Error>> {
    let new_link: Link =  Link {
        Cid: Cid { cid: new_problem_cid.to_owned() },
        Size: 0,
        Name: format!("{}", new_problem_cid)
    };
    dag.links.push(new_link);

    let combined_data = serde_json::to_string(&dag)?;
    fs::write("combined_dag.json", &combined_data).expect("Unable to write file");
        
    let ipfs_api = std::env::var("IPFS_API").unwrap_or_else(|_| "http://172.17.0.1:5001".to_string());
    let url = format!("{}/api/v0/dag/put", ipfs_api);

    let client = Client::new();
    let form = multipart::Form::new().file("file", "combined_dag.json")?;
    let response = client.post(&url)
        .multipart(form)
        .send()?
        .error_for_status()?;

    let body = response.text()?;
    let v: Value = serde_json::from_str(&body)?;
    let cid = v["Cid"]["/"].as_str().ok_or("Failed to extract CID")?;
    
    Ok(cid.to_string())
}


fn remove_links_from_dag(dag: &mut Dag, links: &[String]) {
    let links_set: HashSet<&str> = links.iter().map(String::as_str).collect();
    dag.links.retain(|link| !links_set.contains(link.Name.as_str()));
}


#[cfg(target_arch = "wasm32")]
// Sabre apply must return a bool
pub fn apply(
    request: &TpProcessRequest,
    context: &mut dyn TransactionContext,
) -> Result<bool, ApplyError> {
    let handler = SubmitProblemTransactionHandler::new();
    match handler.apply(request, context) {
        Ok(_) => Ok(true),
        Err(err) => {
            info!("{}", err);
            Err(err)
        }
    }
}
