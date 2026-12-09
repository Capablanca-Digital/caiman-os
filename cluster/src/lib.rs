//! Cluster membership and replicated state for Caimanos nodes.
//!
//! Built on the `openraft` consensus library. What is ours: the storage
//! ([`store`]), the transport ([`net`]) and the node's life in the cluster
//! ([`node`]).
pub mod net;
pub mod node;
pub mod store;
pub mod tls;
pub mod types;

pub use node::{Cluster, Member, Status};
pub use types::{Command, NodeId, Reply};
