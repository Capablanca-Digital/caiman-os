//! Three members on one machine, talking over real HTTP.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use caiman_cluster::{Cluster, Command, Status};
use serde_json::json;

const SECRET: &str = "test-secret";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir()
            .join(format!("caiman-cluster-it-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A member with the HTTP server other members reach it on.
struct Node {
    cluster: Cluster,
    addr: SocketAddr,
    dir: PathBuf,
    server: tokio::task::JoinHandle<()>,
}

impl Node {
    /// Start a member from `dir`, on `port` (0: any free one).
    async fn start(dir: &Path, port: u16) -> Node {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cluster = Cluster::start(dir, &format!("http://{addr}"), SECRET).await.unwrap();
        let routes = cluster.routes();
        let server = tokio::spawn(async move {
            axum::serve(listener, routes).await.unwrap();
        });
        Node { cluster, addr, dir: dir.to_path_buf(), server }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Cut the power: no goodbye, the others find out by its silence.
    async fn kill(self) -> (PathBuf, u16) {
        self.server.abort();
        let _ = self.server.await;
        self.cluster.stop().await;
        (self.dir, self.addr.port())
    }
}

async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn until_async<F, Fut>(what: &str, mut ready: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready().await {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn put(key: &str, value: serde_json::Value) -> Command {
    Command::Put { key: key.to_string(), value }
}

fn leader_of(nodes: &[&Node]) -> Option<usize> {
    nodes.iter().position(|n| n.cluster.status().role == "leader")
}

/// Three members, the first of which founded the cluster.
async fn three(scratch: &Scratch) -> (Node, Node, Node) {
    let a = Node::start(&scratch.0.join("a"), 0).await;
    let b = Node::start(&scratch.0.join("b"), 0).await;
    let c = Node::start(&scratch.0.join("c"), 0).await;
    assert_eq!(a.cluster.status().role, "alone");

    a.cluster.found().await.unwrap();
    until("the founder leads", || a.cluster.status().role == "leader").await;
    a.cluster.add_member(b.cluster.id(), &b.url()).await.unwrap();
    a.cluster.add_member(c.cluster.id(), &c.url()).await.unwrap();
    for node in [&a, &b, &c] {
        until("every member knows the three", || {
            let s = node.cluster.status();
            s.members.len() == 3 && s.members.iter().all(|m| m.voter) && s.leader.is_some()
        })
        .await;
    }
    (a, b, c)
}

#[tokio::test(flavor = "multi_thread")]
async fn three_nodes_form_a_cluster_and_share_what_any_of_them_writes() {
    let scratch = Scratch::new();
    let (a, b, c) = three(&scratch).await;

    let status: Status = a.cluster.status();
    assert_eq!(status.role, "leader");
    assert!(status.has_quorum);
    until("the leader hears from everyone", || {
        a.cluster.status().members.iter().all(|m| m.responding == Some(true))
    })
    .await;
    assert_eq!(b.cluster.status().role, "follower");
    assert_eq!(b.cluster.status().members[0].responding, None, "only the leader knows who answers");

    // Written through a follower, which passes it on to the leader.
    let reply = c.cluster.write(put("vms/web", json!({"node": "c"}))).await.unwrap();
    assert!(reply.applied);
    for node in [&a, &b, &c] {
        until_async("the write reaches every member", || async {
            node.cluster.get("vms/web").await == Some(json!({"node": "c"}))
        })
        .await;
    }

    // Two nodes claim the same VM: exactly one gets it, whoever asks.
    let claim = |who: &str| Command::Swap { key: "vms/db/owner".into(), expect: None, value: Some(json!(who)) };
    let (first, second) = tokio::join!(b.cluster.write(claim("b")), c.cluster.write(claim("c")));
    let (first, second) = (first.unwrap(), second.unwrap());
    assert!(first.applied != second.applied, "one claim wins and one loses: {first:?} {second:?}");

    b.cluster.write(put("nodes/1", json!("x"))).await.unwrap();
    b.cluster.write(put("nodes/2", json!("y"))).await.unwrap();
    until_async("a prefix lists its keys in order", || async {
        a.cluster.list("nodes/").await.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>() == ["nodes/1", "nodes/2"]
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_goes_silent_is_noticed_and_the_rest_carry_on() {
    let scratch = Scratch::new();
    let (a, b, c) = three(&scratch).await;
    let lost = c.cluster.id();
    c.kill().await;

    until("the leader reports the silent member", || {
        let s = a.cluster.status();
        s.members.iter().any(|m| m.id == lost && m.responding == Some(false))
    })
    .await;
    let status = a.cluster.status();
    assert!(status.has_quorum, "two of three is still a majority");
    assert_eq!(status.members.iter().filter(|m| m.responding == Some(true)).count(), 2);

    a.cluster.write(put("k", json!(1))).await.unwrap();
    until_async("the survivor has the write", || async { b.cluster.get("k").await == Some(json!(1)) }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn when_the_leader_dies_another_takes_over_and_it_catches_up_on_return() {
    let scratch = Scratch::new();
    let (a, b, c) = three(&scratch).await;
    a.cluster.write(put("before", json!(true))).await.unwrap();
    let old_leader = a.cluster.id();
    let (dir, port) = a.kill().await;

    until("one of the other two leads", || leader_of(&[&b, &c]).is_some()).await;
    let new_leader = [&b, &c][leader_of(&[&b, &c]).unwrap()];
    assert_ne!(new_leader.cluster.id(), old_leader);
    assert_eq!(new_leader.cluster.get("before").await, Some(json!(true)), "nothing confirmed is lost");
    b.cluster.write(put("during", json!(true))).await.unwrap();

    // Back from the same disk, at the same address.
    let a = Node::start(&dir, port).await;
    assert_eq!(a.cluster.id(), old_leader, "a node keeps its identity");
    until_async("the returning node has what it missed", || async {
        a.cluster.get("during").await == Some(json!(true))
    })
    .await;
    until("and it is a follower now", || a.cluster.status().role == "follower").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_majority_nothing_changes() {
    let scratch = Scratch::new();
    let (a, b, c) = three(&scratch).await;
    b.kill().await;
    c.kill().await;

    until("the leader notices it is alone", || !a.cluster.status().has_quorum).await;
    let refused = a.cluster.write(put("k", json!(1))).await;
    assert!(refused.is_err(), "a write without a majority must not be confirmed");
    assert_eq!(a.cluster.get("k").await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_members_may_use_the_peer_routes() {
    let scratch = Scratch::new();
    let a = Node::start(&scratch.0.join("a"), 0).await;
    a.cluster.found().await.unwrap();
    until("the founder leads", || a.cluster.status().role == "leader").await;

    let http = reqwest::Client::new();
    let write = |secret: Option<&'static str>| {
        let mut request = http.post(format!("{}/cluster/raft/write", a.url())).json(&put("k", json!(1)));
        if let Some(secret) = secret {
            request = request.header("x-caiman-cluster", secret);
        }
        request.send()
    };
    assert_eq!(write(None).await.unwrap().status(), 403);
    assert_eq!(write(Some("wrong")).await.unwrap().status(), 403);
    assert_eq!(a.cluster.get("k").await, None);
    assert_eq!(write(Some(SECRET)).await.unwrap().status(), 200);
    assert_eq!(a.cluster.get("k").await, Some(json!(1)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_joins_by_asking_any_member() {
    let scratch = Scratch::new();
    let a = Node::start(&scratch.0.join("a"), 0).await;
    let b = Node::start(&scratch.0.join("b"), 0).await;
    let c = Node::start(&scratch.0.join("c"), 0).await;
    a.cluster.found().await.unwrap();
    until("the founder leads", || a.cluster.status().role == "leader").await;

    b.cluster.join(&a.url()).await.unwrap();
    // The third asks the second, which is not the leader.
    c.cluster.join(&b.url()).await.unwrap();
    for node in [&a, &b, &c] {
        until("every member knows the three", || {
            let s = node.cluster.status();
            s.members.len() == 3 && s.members.iter().all(|m| m.voter)
        })
        .await;
    }
    assert!(a.cluster.knows(SECRET) && !a.cluster.knows("other"));
}
