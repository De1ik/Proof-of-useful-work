//! Implementation of the PoUW consensus modified for use with Sawtooth.

#![allow(unknown_lints)]

#[macro_use]
extern crate log;

use clap::{clap_app, crate_version};
use log4rs::append::console::ConsoleAppender;
use log4rs::config::{Appender, Config, Logger, Root};
use log4rs::encode::pattern::PatternEncoder;
use sawtooth_sdk::consensus::zmq_driver::ZmqDriver;
use std::process;
use std::time::Duration;

pub mod backlog;
pub mod config;
pub mod engine;
pub mod error;
pub mod node;
pub mod timing;

fn main() {
    let args = parse_args();

    let config = match args.log_config {
        Some(path) => {
            let mut deserializers = log4rs::file::Deserializers::new();
            log4rs_syslog::register(&mut deserializers);

            match log4rs::load_config_file(path, deserializers) {
                Ok(mut config) => {
                    {
                        let root = config.root_mut();
                        root.set_level(args.log_level);
                    }
                    println!("Logging configuration file loaded.");
                    config
                }
                Err(err) => {
                    eprintln!(
                        "Error loading logging configuration file: {:?}\nFalling back to console logging.",
                        err
                    );
                    get_console_config(args.log_level)
                }
            }
        }
        None => {
            println!("Setting up console logging configuration.");
            get_console_config(args.log_level)
        }
    };

    log4rs::init_config(config).unwrap_or_else(|err| {
        eprintln!("Error initializing logging configuration: {:?}", err);
        process::exit(1)
    });

    info!("Started PoUW consensus engine.");
    debug!("Parsed cli arguments.");
    info!("Logging configuration initialized.");

    debug!("Initializing other configuration settings.");
    let mut pouw_config = config::PoUWConfig::default();

    if let Some(base) = args.exponential_retry_base {
        pouw_config.exponential_retry_base = Duration::from_millis(base);
    }
    if let Some(max) = args.exponential_retry_max {
        pouw_config.exponential_retry_max = Duration::from_millis(max);
    }
    if let Some(timeout) = args.update_recv_timeout {
        pouw_config.update_recv_timeout = Duration::from_millis(timeout);
    }
    if let Some(max_log_size) = args.max_log_size {
        pouw_config.max_log_size = max_log_size;
    }

    debug!("Setting up new ZmqDriver.");
    let (driver, _stop) = ZmqDriver::new();
    debug!("Setting up new PouwEngine.");
    let pouw_engine = engine::PouwEngine::new(pouw_config);

    info!("Sawtooth PoUW Engine ({})", env!("CARGO_PKG_VERSION"));

    debug!("Starting ZmqDriver.");
    driver.start(&args.endpoint, pouw_engine).unwrap_or_else(
        |err: sawtooth_sdk::consensus::engine::Error| {
            error!("ZmqDriver start error {}", err);
            process::exit(1);
        },
    );

    info!("Stopping.")
}

#[derive(Clone)]
pub struct PoUWCliArgs {
    log_config: Option<String>,
    log_level: log::LevelFilter,
    endpoint: String,
    exponential_retry_base: Option<u64>,
    exponential_retry_max: Option<u64>,
    update_recv_timeout: Option<u64>,
    max_log_size: Option<u64>,
}

fn parse_args() -> PoUWCliArgs {
    let matches = clap_app!(pouw =>
        (version: crate_version!())
        (about: "PoUW consensus for Sawtooth")
        (@arg connect: -C --connect +takes_value "connection endpoint for validator (default 'tcp://localhost:5050')")
        (@arg verbose: -v --verbose +multiple "increase output verbosity")
        (@arg logconfig: -L --("log-config") +takes_value "path to logging config file")
        (@arg exponential_retry_base: -b --("exponential-retry-base") +takes_value "base timeout for exponential backoff (default 100 ms)")
        (@arg exponential_retry_max: -m --("exponential-retry-max") +takes_value "max timeout for exponential backoff (default 60000 ms)")
        (@arg update_recv_timeout: -u --("update-recv-timeout") +takes_value "timeout for receiving an update from the validator (default 10 ms)")
        (@arg max_log_size: -l --("max-log-size") +takes_value "how large the PoUW log is allowed to get before being pruned (default 10000 messages)"))
    .get_matches();

    let log_config = matches.value_of("logconfig").map(|s| s.into());

    let log_level = match matches.occurrences_of("verbose") {
        0 => log::LevelFilter::Warn,
        1 => log::LevelFilter::Info,
        2 => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    };

    let endpoint = String::from(
        matches
            .value_of("connect")
            .unwrap_or("tcp://localhost:5050"),
    );

    let exponential_retry_base = matches
        .value_of("exponential_retry_base")
        .unwrap_or("")
        .parse::<u64>()
        .ok();

    let exponential_retry_max = matches
        .value_of("exponential_retry_max")
        .unwrap_or("")
        .parse::<u64>()
        .ok();

    let update_recv_timeout = matches
        .value_of("update_recv_timeout")
        .unwrap_or("")
        .parse::<u64>()
        .ok();

    let max_log_size = matches
        .value_of("max_log_size")
        .unwrap_or("")
        .parse::<u64>()
        .ok();

    println!(
        "Starting with configuration: log_config: {:?}, log_level: {:?}, endpoint: {:?}, \
        exponential_retry_base: {:?}, exponential_retry_max: {:?}, update_recv_timeout: {:?}, \
        max_log_size: {:?}",
        log_config,
        log_level,
        endpoint,
        exponential_retry_base,
        exponential_retry_max,
        update_recv_timeout,
        max_log_size
    );

    PoUWCliArgs {
        log_config,
        log_level,
        endpoint,
        exponential_retry_base,
        exponential_retry_max,
        update_recv_timeout,
        max_log_size,
    }
}

fn get_console_config(log_level: log::LevelFilter) -> Config {
    let stdout = ConsoleAppender::builder()
        .encoder(Box::new(PatternEncoder::new(
            "{d(%Y-%m-%d %H:%M:%S)} | {h({l:5.5})} | {m}{n}",
        )))
        .build();

    Config::builder()
        .appender(Appender::builder().build("stdout", Box::new(stdout)))
        .logger(Logger::builder().build("hyper::proto", log::LevelFilter::Error))
        .logger(Logger::builder().build("reqwest::connect", log::LevelFilter::Error))
        .build(Root::builder().appender("stdout").build(log_level))
        .unwrap_or_else(|err| {
            error!("Error building logging configuration: {:?}", err);
            process::exit(1)
        })
}
