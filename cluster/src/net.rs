//! How nodes talk to each other: JSON over HTTP, served by each node's API.
//!
//! Four calls, one per message of the consensus protocol. The paths are
//! under `/cluster/raft/`; whoever embeds this must only let cluster members
//! reach them.

use std::future::Future;
use std::io::Cursor;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use openraft::alias::{SnapshotMetaOf, SnapshotOf, VoteOf};
use openraft::error::{NetworkError, RPCError, ReplicationClosed, StreamingError, Unreachable};
use openraft::network::{RPCOption, RaftNetworkFactory, RaftNetworkV2};
use openraft::raft::{
    AppendEntriesRequest, AppendResult, SnapshotResponse, StreamAppendResult, TransferLeaderRequest, TransferLeaderResponse, VoteRequest,
    VoteResponse,
};
use openraft::{BasicNode, OptionalSend};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::types::{NodeId, Raft, TypeConfig};

/// A snapshot on the wire.
#[derive(Serialize, Deserialize)]
struct SnapshotMessage {
    vote: VoteOf<TypeConfig>,
    meta: SnapshotMetaOf<TypeConfig>,
    state: Vec<u8>,
}

/// Makes the connection to each peer.
#[derive(Clone)]
pub struct Network {
    way: Arc<crate::node::Way>,
}

impl Network {
    pub fn new(way: Arc<crate::node::Way>) -> Self {
        Network { way }
    }
}

/// The line to one peer.
pub struct Peer {
    way: Arc<crate::node::Way>,
    /// The peer's API as the cluster's membership has it, `http://host:port`.
    /// Where to call it is decided at each call: the cluster may have moved
    /// to its secure port since this line was opened.
    base: String,
}

/// Why a call to a peer failed, as far as the caller cares.
enum CallError {
    /// Nobody answered: wait before trying again.
    Unreachable(reqwest::Error),
    /// Something answered, but not with what was asked for.
    Failed(std::io::Error),
}

impl Peer {
    async fn call<Q: Serialize, R: DeserializeOwned>(
        &self,
        path: &str,
        body: &Q,
        option: &RPCOption,
    ) -> Result<R, CallError> {
        let response = self
            .way
            .http
            .post(format!("{}/cluster/raft/{path}", self.way.to(&self.base)))
            .header(crate::node::SECRET_HEADER, &self.way.secret)
            .timeout(option.hard_ttl())
            .json(body)
            .send()
            .await
            .map_err(|e| if e.is_connect() || e.is_timeout() { CallError::Unreachable(e) } else { CallError::Failed(std::io::Error::other(e)) })?;
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            return Err(CallError::Failed(std::io::Error::other(format!("{status}: {text}"))));
        }
        response.json().await.map_err(|e| CallError::Failed(std::io::Error::other(e)))
    }
}

impl From<CallError> for RPCError<TypeConfig> {
    fn from(e: CallError) -> Self {
        match e {
            CallError::Unreachable(e) => RPCError::Unreachable(Unreachable::new(&e)),
            CallError::Failed(e) => RPCError::Network(NetworkError::new(&e)),
        }
    }
}

impl From<CallError> for StreamingError<TypeConfig> {
    fn from(e: CallError) -> Self {
        match e {
            CallError::Unreachable(e) => StreamingError::Unreachable(Unreachable::new(&e)),
            CallError::Failed(e) => StreamingError::Network(NetworkError::new(&e)),
        }
    }
}

impl RaftNetworkFactory<TypeConfig> for Network {
    type Network = Peer;

    async fn new_client(&mut self, _target: NodeId, node: &BasicNode) -> Peer {
        Peer { way: self.way.clone(), base: node.addr.trim_end_matches('/').to_string() }
    }
}

impl RaftNetworkV2<TypeConfig> for Peer {
    type SnapshotData = Cursor<Vec<u8>>;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        let result: StreamAppendResult<TypeConfig> = self.call("append", &rpc, &option).await?;
        Ok(result.map_err(Into::into))
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        Ok(self.call("vote", &rpc, &option).await?)
    }

    /// The leader asking another member to take the lead. Without this
    /// the library's answer is that it cannot be done, and a leader that
    /// wants to step aside stays where it is.
    async fn transfer_leader(
        &mut self,
        rpc: TransferLeaderRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<TransferLeaderResponse<TypeConfig>, RPCError<TypeConfig>> {
        Ok(self.call("transfer", &rpc, &option).await?)
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<TypeConfig>,
        snapshot: SnapshotOf<TypeConfig, Self::SnapshotData>,
        _cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        // The whole state in one message: it is a small map, not a database.
        let message = SnapshotMessage { vote, meta: snapshot.meta, state: snapshot.snapshot.into_inner() };
        Ok(self.call("snapshot", &message, &option).await?)
    }
}

// ---- the receiving side ---------------------------------------------------------

type Failure = (StatusCode, String);

fn failure(e: impl std::fmt::Display) -> Failure {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

async fn append(
    State(raft): State<Arc<Raft>>,
    Json(rpc): Json<AppendEntriesRequest<TypeConfig>>,
) -> Result<Json<StreamAppendResult<TypeConfig>>, Failure> {
    let result = raft.append_entries(rpc).await.map_err(failure)?;
    Ok(Json(result.map_err(Into::into)))
}

async fn vote(
    State(raft): State<Arc<Raft>>,
    Json(rpc): Json<VoteRequest<TypeConfig>>,
) -> Result<Json<VoteResponse<TypeConfig>>, Failure> {
    Ok(Json(raft.vote(rpc).await.map_err(failure)?))
}

async fn transfer(
    State(raft): State<Arc<Raft>>,
    Json(rpc): Json<TransferLeaderRequest<TypeConfig>>,
) -> Result<Json<TransferLeaderResponse<TypeConfig>>, Failure> {
    Ok(Json(raft.handle_transfer_leader(rpc).await.map_err(failure)?))
}

async fn snapshot(
    State(raft): State<Arc<Raft>>,
    Json(message): Json<SnapshotMessage>,
) -> Result<Json<SnapshotResponse<TypeConfig>>, Failure> {
    let snapshot =
        SnapshotOf::<TypeConfig, Cursor<Vec<u8>>> { meta: message.meta, snapshot: Cursor::new(message.state) };
    Ok(Json(raft.install_full_snapshot(message.vote, snapshot).await.map_err(failure)?))
}

/// The routes peers call. Mount at the root of the node's API.
pub fn peer_routes(raft: Arc<Raft>) -> Router {
    Router::new()
        .route("/cluster/raft/append", post(append))
        .route("/cluster/raft/vote", post(vote))
        .route("/cluster/raft/transfer", post(transfer))
        .route("/cluster/raft/snapshot", post(snapshot))
        .with_state(raft)
}
