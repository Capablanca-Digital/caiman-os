//! The types the consensus library is instantiated with.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// A change to the cluster's shared state. The state is a map from string
/// keys to JSON values; what the keys mean is up to the layers above
/// (`nodes/…`, `vms/…`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Command {
    /// Store `value` under `key`, replacing what was there.
    Put { key: String, value: serde_json::Value },
    /// Remove `key`.
    Delete { key: String },
    /// Store `value` under `key` only if what is there now equals `expect`
    /// (`None`: only if the key is absent). The way to change something
    /// without overwriting what another node did meanwhile.
    Swap { key: String, expect: Option<serde_json::Value>, value: Option<serde_json::Value> },
}

impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Command::Put { key, .. } => write!(f, "put {key}"),
            Command::Delete { key } => write!(f, "delete {key}"),
            Command::Swap { key, .. } => write!(f, "swap {key}"),
        }
    }
}

/// What applying a command did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    /// False only for a `Swap` whose expectation did not hold.
    pub applied: bool,
    /// What was under the key before.
    pub previous: Option<serde_json::Value>,
}

openraft::declare_raft_types!(
    /// Node ids are numbers; a node is known by the base URL of its API.
    pub TypeConfig:
        D = Command,
        R = Reply,
        Node = openraft::BasicNode,
);

pub type NodeId = u64;
pub type Raft = openraft::Raft<TypeConfig, crate::store::StateMachine>;

/// The shared state itself.
pub type Data = BTreeMap<String, serde_json::Value>;

/// Apply one command to the state.
pub fn apply(data: &mut Data, command: &Command) -> Reply {
    match command {
        Command::Put { key, value } => Reply { applied: true, previous: data.insert(key.clone(), value.clone()) },
        Command::Delete { key } => Reply { applied: true, previous: data.remove(key) },
        Command::Swap { key, expect, value } => {
            let current = data.get(key).cloned();
            if current != *expect {
                return Reply { applied: false, previous: current };
            }
            match value {
                Some(value) => data.insert(key.clone(), value.clone()),
                None => data.remove(key),
            };
            Reply { applied: true, previous: current }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn put_and_delete_report_what_was_there() {
        let mut data = Data::new();
        let put = |v| Command::Put { key: "k".into(), value: v };
        assert_eq!(apply(&mut data, &put(json!(1))), Reply { applied: true, previous: None });
        assert_eq!(apply(&mut data, &put(json!(2))), Reply { applied: true, previous: Some(json!(1)) });
        assert_eq!(apply(&mut data, &Command::Delete { key: "k".into() }).previous, Some(json!(2)));
        assert!(data.is_empty());
    }

    #[test]
    fn a_swap_changes_nothing_unless_the_expectation_holds() {
        let mut data = Data::new();
        let swap = |expect, value| Command::Swap { key: "vm".into(), expect, value };

        // Claim a VM for node 1, only if nobody has it.
        assert!(apply(&mut data, &swap(None, Some(json!("node-1")))).applied);
        // Node 2 tries the same and is told who has it.
        let lost = apply(&mut data, &swap(None, Some(json!("node-2"))));
        assert_eq!(lost, Reply { applied: false, previous: Some(json!("node-1")) });
        assert_eq!(data["vm"], json!("node-1"));
        // Taking it over from node 1 specifically works.
        assert!(apply(&mut data, &swap(Some(json!("node-1")), Some(json!("node-2")))).applied);
        // And releasing it.
        assert!(apply(&mut data, &swap(Some(json!("node-2")), None)).applied);
        assert!(data.is_empty());
    }
}
