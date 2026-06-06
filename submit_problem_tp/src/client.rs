use lib::payload::{get_reward_per_gb, ProblemPayload};
use log::{info, error};
use rand::{thread_rng, Rng};
use protobuf::{Message, RepeatedField};
use openssl::sha::sha512;
use sawtooth_sdk::processor::handler::ApplyError;
use sha2::{Digest, Sha512};
use sawtooth_sdk::messages::transaction::{Transaction, TransactionHeader};
use sawtooth_sdk::signing::{create_context, CryptoFactory};
use sawtooth_sdk::messages::batch::{BatchHeader, Batch, BatchList};
use clap::{clap_app, crate_version};
use std::error::Error;
use reqwest::blocking::Client;


// 1. Create the Transaction Header
fn create_transaction_header(public_key: String, payload_bytes: &[u8]) -> Vec<u8> {
    let mut txn_header = TransactionHeader::new();
    txn_header.set_family_name(String::from("submit-problem"));
    txn_header.set_family_version(String::from("1.0"));

    // Generating a random 128 bit number to use as a nonce
    let mut nonce = [0u8; 16];
    thread_rng()
        .try_fill(&mut nonce[..])
        .expect("Error generating random nonce");
    txn_header.set_nonce(to_hex_string(&nonce.to_vec()));

    let digest = hex::encode(Sha512::digest(b"submit-problem"));
    let namespace = &digest[..6];
    let address = namespace.to_string() + &digest[digest.len() - 64..].to_string();

    let input_vec: Vec<String> = vec![address.clone()];
    let output_vec: Vec<String> = vec![address];

    txn_header.set_inputs(RepeatedField::from_vec(input_vec));
    txn_header.set_outputs(RepeatedField::from_vec(output_vec));

    txn_header.set_signer_public_key(public_key.clone());
    txn_header.set_batcher_public_key(public_key);

    txn_header.set_payload_sha512(to_hex_string(&sha512(&payload_bytes).to_vec()));

    let txn_header_bytes = txn_header
        .write_to_bytes()
        .expect("Error converting transaction header to bytes");

    txn_header_bytes

}


fn to_hex_string(bytes: &Vec<u8>) -> String {
    let strs: Vec<String> = bytes.iter()
        .map(|b| format!("{:02x}", b))
        .collect();
    strs.join("")
}


// 2. Create the Transaction
fn create_transaction(txn_header_bytes: Vec<u8>, signature: String, payload_bytes: &[u8]) -> Transaction {
    let mut txn = Transaction::new();

    txn.set_header(txn_header_bytes.to_vec());
    txn.set_header_signature(signature);
    txn.set_payload(payload_bytes.to_vec());

    txn
}


// 3. Create the BatchHeader
fn create_batch_header(public_key: String, txn: Transaction) -> Vec<u8> {
    let mut batch_header = BatchHeader::new();

    batch_header.set_signer_public_key(public_key);

    let transaction_ids = vec![txn.clone()]
        .iter()
        .map(|trans| String::from(trans.get_header_signature()))
        .collect();

    batch_header.set_transaction_ids(RepeatedField::from_vec(transaction_ids));

    let batch_header_bytes = batch_header
        .write_to_bytes()
        .expect("Error converting batch header to bytes");

    batch_header_bytes
}


// 4. Create the Batch
fn create_batch(signature: String, batch_header_bytes: Vec<u8>, txn: Transaction) -> Batch {
    let mut batch = Batch::new();

    batch.set_header(batch_header_bytes);
    batch.set_header_signature(signature);
    batch.set_transactions(RepeatedField::from_vec(vec![txn]));

    batch
}


// 5. Encode the Batch in a BatchList
fn encode_batches_to_batchlist(batch: Batch) -> Vec<u8> {
    let mut batch_list = BatchList::new();

    batch_list.set_batches(RepeatedField::from_vec(vec![batch]));
    let batch_list_bytes = batch_list
        .write_to_bytes()
        .expect("Error converting batch list to bytes");

    batch_list_bytes
}


// 6. Submit the BatchList to the Validator
fn submit_to_validator(batch_list_bytes: Vec<u8>, url: String) -> Result<(), Box<dyn Error>> {
    let client = Client::new();
    let batches_url = format!("{}/batches", url);

    let res = client.post(&batches_url)
                    .header("Content-Type", "application/octet-stream")
                    .body(batch_list_bytes)
                    .send()?;

    let status = res.status(); 
    let body = res.text()?;

    if !status.is_success() {
        let error_message = format!("Failed to submit transaction: {} - {}", status, body);
        return Err(Box::new(std::io::Error::new(std::io::ErrorKind::Other, error_message)));
    }

    info!("Response Status: {}, Body: {}", status, body);

    Ok(())
}


pub fn submit_payload(payload: &[u8], url: String) -> Result<(), Box<dyn Error>> {
    let context = create_context("secp256k1")
                .expect("Error creating the right context");
    let private_key = context
                .new_random_private_key()
                .expect("Error generating a new Private Key");
    let crypto_factory = CryptoFactory::new(context.as_ref());
    let signer = crypto_factory.new_signer(private_key.as_ref());
    let public_key = signer.get_public_key()
                                   .expect("Error retrieving Public Key")
                                   .as_hex();

    // transaction
    let txn_header_bytes = create_transaction_header(public_key.clone(), payload);
    let signature = signer.sign(&txn_header_bytes)
                                  .expect("Error signing the transaction header");
    let txn = create_transaction(txn_header_bytes, signature, payload);

    // batch
    let batch_header = create_batch_header(public_key.clone(), txn.clone());
    let signature = signer
        .sign(&batch_header)
        .expect("Error signing the batch header");
    let batch = create_batch(signature, batch_header, txn);

    let batch_list = encode_batches_to_batchlist(batch);
    return submit_to_validator(batch_list, url);

}


fn main() -> Result<(), ApplyError> {
    let matches = clap_app!(pouw =>
        (version: crate_version!())
        (about: "Submit problem transaction processor client for PoUW consensus ecosystem.")
        (@arg url: -u --url +takes_value +required "Specify the REST API URL")
        
        (@subcommand check =>
            (about: "Check current reward per GB")
            (@arg check: --check +takes_value "Check reward per GB")
        )
        
        (@subcommand submit =>
            (about: "Enable problem submission mode")
            (@arg cid: -c --cid +takes_value required_if("submit", "true") "CID of the problem folder")
            (@arg reward: -r --reward +takes_value required_if("submit", "true") "Reward for solving the problem")
            (@arg key: -k --key +takes_value "Path to private key file (optional)")
        )
    )
    .get_matches();

    let url = matches.value_of("url").unwrap();

    if let Some(_matches) = matches.subcommand_matches("check") {
        match get_reward_per_gb(url) {
            Ok(reward) => println!("Current reward per GB: {:.4}", reward),
            Err(e) => println!("Error fetching reward per GB: {}", e),
        }
    } else if let Some(matches) = matches.subcommand_matches("submit")  {
        let cid = matches.value_of("cid").expect("Content identifier is required");
        let reward = matches.value_of("reward")
            .expect("Reward is required.")
            .parse::<f64>()
            .expect("Reward is invalid.");

        let payload_data = format!("{},{},{}", cid, reward, url);

        let _payload = match ProblemPayload::new(payload_data.as_bytes()) {
            Ok(payload) => payload, 
            Err(e) => return Err(e.into())
        };

        match submit_payload(payload_data.as_bytes(), url.to_string()) {
            Ok(()) => println!("Problem successfully submitted."),
            Err(e) => println!("Error submitting problem to network: {}", e),
        }
    } else {
        println!("Error: invalid argument; use --help for more information.")
    }

    Ok(())
}
