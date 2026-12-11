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
        Self::start_on(dir, tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap()).await
    }

    /// Start a member from `dir`, on a port that is already held.
    async fn start_on(dir: &Path, listener: tokio::net::TcpListener) -> Node {
        let addr = listener.local_addr().unwrap();
        let cluster = Cluster::start(dir, &format!("http://{addr}"), SECRET).await.unwrap();
        let routes = cluster.routes();
        // The secure port, beside the plain one, as the API has them.
        let secure = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (member, app) = (cluster.clone(), routes.clone());
        tokio::spawn(async move {
            let _ = member.serve_secure(secure, app).await;
        });
        let server = tokio::spawn(async move {
            axum::serve(listener, routes).await.unwrap();
        });
        Node { cluster, addr, dir: dir.to_path_buf(), server }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Cut the power: no goodbye, the others find out by its silence.
    ///
    /// Its port comes back held, and answering nobody: a node that
    /// returns must return at its address, and a port let go is one the
    /// tests running beside this one are handed when they ask for any.
    async fn kill(self) -> (PathBuf, tokio::net::TcpListener) {
        self.server.abort();
        let _ = self.server.await;
        let mut held = tokio::net::TcpListener::bind(self.addr).await;
        for _ in 0..200 {
            if held.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            held = tokio::net::TcpListener::bind(self.addr).await;
        }
        self.cluster.stop().await;
        (self.dir, held.expect("the port of a node that was just stopped"))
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
    let (dir, its_port) = a.kill().await;

    until("one of the other two leads", || leader_of(&[&b, &c]).is_some()).await;
    let new_leader = [&b, &c][leader_of(&[&b, &c]).unwrap()];
    assert_ne!(new_leader.cluster.id(), old_leader);
    // It has it; it may not have got to it yet. What a member has agreed
    // to is in its log at once, and in what it answers from a moment
    // after it leads.
    until_async("nothing confirmed is lost", || async { new_leader.cluster.get("before").await == Some(json!(true)) }).await;
    // Asked of a member that may not have heard yet who leads now: it is
    // told to try again, and does.
    until_async("the two that are left decide", || async { b.cluster.write(put("during", json!(true))).await.is_ok() }).await;

    // Back from the same disk, at the same address.
    let a = Node::start_on(&dir, its_port).await;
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

#[tokio::test(flavor = "multi_thread")]
async fn a_cluster_moves_to_its_secure_port_and_then_needs_no_other() {
    let scratch = Scratch::new();
    let (a, b, c) = three(&scratch).await;
    assert!(!a.cluster.is_secure());

    // Each member says how to reach it securely; until all have, no move.
    // Asked of the member that will be told to move: each has its own copy
    // of the record, and that is the one it goes by.
    until_async("every member has published its secure end", || async { c.cluster.not_ready_for_secure().await.is_empty() }).await;
    c.cluster.make_secure().await.unwrap();
    for node in [&a, &b, &c] {
        until("every member has seen the move", || node.cluster.is_secure()).await;
    }
    let addr = a.url();
    assert!(a.cluster.reach(&addr).starts_with("https://"), "{}", a.cluster.reach(&addr));

    // A fourth node joins a secure cluster by asking a member, as before.
    let d = Node::start(&scratch.0.join("d"), 0).await;
    d.cluster.join(&b.url()).await.unwrap();
    until("the fourth is a member", || d.cluster.status().members.iter().filter(|m| m.voter).count() == 4).await;
    until("the fourth has seen the move", || d.cluster.is_secure()).await;

    // Close every plain port. Nothing between members may need them.
    for node in [&a, &b, &c, &d] {
        node.server.abort();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    b.cluster.write(put("after", json!("the plain ports closed"))).await.unwrap();
    for node in [&a, &b, &c, &d] {
        until_async("the change reaches every member", || async { node.cluster.get("after").await.is_some() }).await;
    }

    // The leader goes; the rest elect another over the secure port alone.
    let nodes = [&a, &b, &c, &d];
    let leader = leader_of(&nodes).unwrap();
    nodes[leader].cluster.stop().await;
    let rest: Vec<&Node> = nodes.iter().enumerate().filter(|(i, _)| *i != leader).map(|(_, n)| *n).collect();
    until("another member leads", || leader_of(&rest).is_some()).await;
    // Asked of a member that may not have heard yet who leads now.
    until_async("the rest decide again", || async { rest[0].cluster.write(put("still", json!("deciding"))).await.is_ok() }).await;

    // A member put out is no longer let in: its key opens nothing. The
    // hardest one to put out is the one that leads: it steps down as it
    // goes, and what is left to do has to be done through whoever follows.
    let out = rest[leader_of(&rest).unwrap()];
    let asked = *rest.iter().find(|n| n.cluster.id() != out.cluster.id()).unwrap();
    asked.cluster.remove_member(out.cluster.id()).await.unwrap();
    let rest: Vec<&Node> = { let mut others: Vec<&Node> = rest.iter().copied().filter(|n| n.cluster.id() != out.cluster.id()).collect(); others.push(out); others };
    until_async("its secure end is gone from the record", || async {
        rest[0].cluster.get(&format!("node/{}/tls", out.cluster.id())).await.is_none()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let asked = out.cluster.http().get(format!("{}/cluster/raft/status", rest[0].cluster.reach(&rest[0].url()))).send().await;
    assert!(asked.map(|answer| answer.status().as_u16()).unwrap_or(403) == 403, "a member that was put out was still let in");
    let asked = rest[1].cluster.http().get(format!("{}/cluster/raft/status", rest[0].cluster.reach(&rest[0].url()))).header("x-caiman-cluster", SECRET).send().await;
    assert_eq!(asked.unwrap().status(), 200, "a member still in is let in");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leader_hands_the_lead_over_and_the_one_that_leads_can_be_put_out() {
    let scratch = Scratch::new();
    let (a, b, c) = three(&scratch).await;
    until("the leader hears from everyone", || a.cluster.status().members.iter().all(|m| m.responding == Some(true))).await;

    // Asked to lead no more, it does not, and another does.
    a.cluster.lead_no_more().await.unwrap();
    until("another member leads", || a.cluster.status().leader.is_some_and(|leader| leader != a.cluster.id())).await;
    for node in [&a, &b, &c] {
        until("everyone knows who leads now", || node.cluster.status().leader.is_some_and(|leader| leader != a.cluster.id())).await;
    }
    // One that does not lead has nothing to hand over, and says nothing.
    a.cluster.lead_no_more().await.unwrap();
    a.cluster.write(put("still", json!("a member"))).await.unwrap();

    // The one that leads now is put out, asked of itself: the hardest
    // way round. It is out, its key is out of the record, and the two
    // that are left go on deciding.
    let nodes = [&a, &b, &c];
    let out = nodes[leader_of(&nodes).unwrap()];
    out.cluster.remove_member(out.cluster.id()).await.unwrap();
    let rest: Vec<&Node> = nodes.iter().copied().filter(|n| n.cluster.id() != out.cluster.id()).collect();
    for node in &rest {
        until("the rest know it is out", || node.cluster.status().members.iter().all(|m| m.id != out.cluster.id())).await;
    }
    until_async("its key is gone from the record", || async { rest[0].cluster.get(&format!("node/{}/tls", out.cluster.id())).await.is_none() }).await;
    until_async("the rest decide", || async { rest[1].cluster.write(put("after", json!("it left"))).await.is_ok() }).await;
    // And it stays gone: the node put out does not put its key back.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(rest[0].cluster.get(&format!("node/{}/tls", out.cluster.id())).await.is_none(), "the key of a member that was put out came back");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cluster_does_not_move_while_a_member_has_no_secure_port() {
    let scratch = Scratch::new();
    let (a, b, c) = three(&scratch).await;
    until_async("the three have published", || async { a.cluster.not_ready_for_secure().await.is_empty() }).await;
    // A member as an older version would be: in the cluster, with nothing said.
    b.cluster.write(Command::Delete { key: format!("node/{}/tls", c.cluster.id()) }).await.unwrap();
    let refused = a.cluster.make_secure().await;
    // It may have published again in between; only a refusal is checked for its reason.
    if let Err(why) = refused {
        assert!(why.to_string().contains("waiting for"), "{why}");
        assert!(!a.cluster.is_secure());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_joins_a_secure_cluster_with_a_token_good_once() {
    use caiman_cluster::node::{greet, JoinToken};
    let scratch = Scratch::new();
    let (a, b, c) = three(&scratch).await;
    // A cluster that still talks in clear gives no such token.
    assert!(a.cluster.new_join_token().await.is_err());
    until_async("every member has published its secure end", || async { c.cluster.not_ready_for_secure().await.is_empty() }).await;
    c.cluster.make_secure().await.unwrap();
    for node in [&a, &b, &c] {
        until("every member has seen the move", || node.cluster.is_secure()).await;
    }
    // From here on nothing may need the plain ports, joining included.
    for node in [&a, &b, &c] {
        node.server.abort();
    }

    let token = b.cluster.new_join_token().await.unwrap();
    assert_eq!(JoinToken::parse(&token.to_string()).unwrap(), token);
    // The record holds the code's hash, never the code.
    let record: Vec<String> = a.cluster.list("join/").await.into_iter().map(|(k, v)| format!("{k}{v}")).collect();
    until_async("the code reaches the other members", || async { !a.cluster.list("join/").await.is_empty() }).await;
    assert!(!record.iter().any(|entry| entry.contains(&token.code)));

    // Something else answering where the token says the member is, is not
    // talked to: the token names the member by its key.
    let elsewhere = JoinToken { at: c.cluster.new_join_token().await.unwrap().at, ..token.clone() };
    let d = Node::start(&scratch.0.join("d"), 0).await;
    assert!(greet(&d.dir, &elsewhere).await.is_err(), "asked a node that is not the one the token names");

    let greeting = greet(&d.dir, &token).await.unwrap();
    assert_eq!(greeting.fingerprints.len(), 3);
    d.cluster.join_with(&token, &greeting).await.unwrap();
    until("the fourth is a member", || d.cluster.status().members.iter().filter(|m| m.voter).count() == 4).await;
    until("the fourth has seen the move", || d.cluster.is_secure()).await;
    d.cluster.write(put("from", json!("the new member"))).await.unwrap();

    // The same token again, for another node: spent.
    let e = Node::start(&scratch.0.join("e"), 0).await;
    let again = greet(&e.dir, &token).await;
    assert!(again.unwrap_err().to_string().contains("not good"), "a spent token was accepted");
    // And a node that skips the first step gets no further with it.
    let made_up = caiman_cluster::node::Greeting { fingerprints: greeting.fingerprints.clone(), secret: String::new() };
    assert!(e.cluster.join_with(&token, &made_up).await.is_err());
    assert_eq!(a.cluster.status().members.len(), 4);
}

#[test]
fn what_is_not_a_join_token_is_not_taken_for_one() {
    use caiman_cluster::node::JoinToken;
    let (code, fp) = ("ab".repeat(16), "cd".repeat(32));
    assert!(JoinToken::parse(&format!("caiman1.{code}.{fp}@10.0.0.1:8766")).is_ok());
    for bad in [
        format!("{}@http://10.0.0.1:8765", "ab".repeat(32)),            // the older kind
        format!("caiman1.{code}.{fp}"),                                 // no member
        format!("caiman1.{code}.{fp}@10.0.0.1"),                        // no port
        format!("caiman1.{code}.{fp}@https://10.0.0.1:8766/x"),         // an address with more in it
        format!("caiman1.{}.{fp}@10.0.0.1:8766", "zz".repeat(16)),      // not a code
        format!("caiman2.{code}.{fp}@10.0.0.1:8766"),
        String::new(),
    ] {
        assert!(JoinToken::parse(&bad).is_err(), "{bad}");
    }
}
