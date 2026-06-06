//! PoUW-specific error messages

use std::error::Error;
use std::fmt;
use protobuf::error::ProtobufError;
use sawtooth_sdk::consensus::engine::Error as ServError;


/// Errors that might occur in a PoUW Node
#[derive(Debug)]
pub enum PouwError {
    SerializationError(String, ProtobufError),

    ServiceError(String, ServError),

    InvalidMessage(String),

    InternalError(String),

    CommitingBlock(Vec<u8>),
    
    InvalidPouw(String),

    NoProblemsAvailable(String),

    InvalidProblem(String),

    TimerInterrupt(String),

    ShutDown(),
}

impl Error for PouwError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            PouwError::SerializationError(_, err) => Some(err),
            PouwError::ServiceError(_, err) => Some(err),
            PouwError::InvalidMessage(_) => None,
            PouwError::InternalError(_) => None,
            PouwError::CommitingBlock(_) => None,
            PouwError::InvalidPouw(_) => None,
            PouwError::NoProblemsAvailable(_) => None,
            PouwError::InvalidProblem(_) => None,
            PouwError::ShutDown() => None,
            PouwError::TimerInterrupt(_) => None
        }
    }
}

impl fmt::Display for PouwError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            PouwError::SerializationError(desc, pb_err) => write!(f, "{} due to: {}", desc, pb_err),
            PouwError::ServiceError(desc, serv_err) => write!(f, "{} due to: {}", desc, serv_err),
            PouwError::InvalidMessage(description) => write!(f, "{}", description),
            PouwError::InternalError(description) => write!(f, "{}", description),
            PouwError::CommitingBlock(block_id) => write!(f, "{:?}", block_id),
            PouwError::InvalidPouw(description) => write!(f, "{}", description),
            PouwError::NoProblemsAvailable(description) => write!(f, "{}", description),
            PouwError::InvalidProblem(description) => write!(f, "{}", description),
            PouwError::ShutDown() => write!(f, "Shutting down..."),
            PouwError::TimerInterrupt(description) => write!(f, "{}", description),
        }
    }
}
