//! Smelter protocol v1. REST endpoints live under /api/v1 and the agent uses
//! JSON text frames over /api/v1/agent. An attempt belongs to one socket.
//! A lost connection or lease terminates that attempt as Lost. Only pipeline
//! jobs explicitly marked safe may spawn one additional attempt.
//! The first committed terminal transition wins. A preceding cancel request
//! turns Finished into Cancelled. Log seq starts at zero per attempt, repeats
//! are ignored, and gaps fail the session. Stale IDs never update another job.

use serde::{Deserialize, Serialize};
mod accelerator;
pub mod extensions;
pub mod git;
pub mod integration_profile;
pub mod lode;
mod pipeline;
pub mod resources;
pub mod uba;
pub use accelerator::*;
pub use pipeline::*;

/// Both sides check this during the HTTP upgrade, before any assignment.
/// Workers and servers from M0–M4 speak v1 without a version header.
pub const PROTOCOL_HEADER: &str = "x-smelter-protocol";
pub const WIRE_VERSION: &str = "1";

pub fn compatible<'a>(values: impl IntoIterator<Item = &'a [u8]>) -> bool {
    let mut values = values.into_iter();
    values.next().unwrap_or(b"1") == WIRE_VERSION.as_bytes() && values.next().is_none()
}

#[derive(Serialize, Deserialize)]
pub struct Token {
    pub token: String,
}

pub type Register = Token;

#[derive(Serialize, Deserialize)]
pub struct Registered {
    pub agent_id: String,
    pub token: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StartRun {
    pub command: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Running,
    Cancelling,
    Succeeded,
    Failed,
    Cancelled,
    Lost,
}

impl Status {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Lost
        )
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Run {
    /// Registered project at submission, absent on direct commands and ad-hoc plans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accelerator: Option<AcceleratorSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceleration: Option<Acceleration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Capabilities>,
    pub run_id: String,
    pub job_id: String,
    pub attempt_id: Option<String>,
    pub command: Vec<String>,
    pub status: Status,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
    /// Unix time in milliseconds.
    pub created_at: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LogChunk {
    pub text: String,
    /// Byte offset from the beginning of the log, on a UTF-8 boundary.
    pub next: u64,
    /// No more bytes available at this instant. Check run status separately.
    pub eof: bool,
}

pub const MAX_AGENT_MESSAGE: usize = 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentMessage {
    Hello {
        capabilities: Capabilities,
    },
    /// Only in response to RefreshExtensions. Same encoded overhead as Hello.
    Ready {
        capabilities: Capabilities,
    },
    Heartbeat,
    Log {
        attempt_id: String,
        seq: u64,
        text: String,
    },
    Finished {
        attempt_id: String,
        exit_code: Option<i32>,
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        acceleration: Option<Acceleration>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Heartbeat,
    RefreshExtensions,
    ReleaseExtensions,
    Assign {
        run_id: String,
        job_id: String,
        attempt_id: String,
        command: Vec<String>,
        lease_secs: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job: Option<Box<Assignment>>,
    },
    Cancel {
        attempt_id: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn negotiate_wire_protocol_before_assigning() {
        assert!(compatible([]));
        assert!(compatible([b"1".as_slice()]));
        assert!(!compatible([b"2".as_slice()]));
        assert!(!compatible([b"1".as_slice(), b"1".as_slice()]));
        assert!(!compatible([b"".as_slice()]));
    }

    fn roundtrip<T: Serialize + serde::de::DeserializeOwned>(value: Value) {
        let message = serde_json::from_value::<T>(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(message).unwrap(), value);
    }

    #[test]
    fn v1_fixtures() {
        roundtrip::<Register>(json!({"token":"single_use"}));
        roundtrip::<Registered>(json!({"agent_id":"a","token":"session"}));
        roundtrip::<StartRun>(json!({"command":["echo","hello world"]}));
        roundtrip::<ServerMessage>(
            json!({"type":"assign","run_id":"r","job_id":"j","attempt_id":"t","command":["echo","hello world"],"lease_secs":15}),
        );
        roundtrip::<ServerMessage>(json!({"type":"heartbeat"}));
        roundtrip::<AgentMessage>(json!({"type":"heartbeat"}));
        roundtrip::<AgentMessage>(
            json!({"type":"log","attempt_id":"t","seq":0,"text":"hello world\n"}),
        );
        roundtrip::<ServerMessage>(json!({"type":"cancel","attempt_id":"t"}));
        roundtrip::<AgentMessage>(
            json!({"type":"finished","attempt_id":"t","exit_code":null,"reason":"cancelled"}),
        );
        roundtrip::<Run>(
            json!({"run_id":"r","job_id":"j","attempt_id":"t","command":["echo","hello world"],"status":"cancelled","exit_code":null,"reason":"cancelled","created_at":1000}),
        );
        roundtrip::<LogChunk>(json!({"text":"да","next":4,"eof":true}));
    }
}
