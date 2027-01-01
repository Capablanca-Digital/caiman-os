//! The program itself, run against an API that only remembers what it was
//! asked and answers as the real one does.

use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::IntoResponse;
use axum::Json;
use serde_json::{json, Value};

/// One request as the API saw it: method, path with query, token, body.
type Asked = (String, String, String, Value);

#[derive(Clone, Default)]
struct Fake {
    asked: Arc<Mutex<Vec<Asked>>>,
    clustered: bool,
}

async fn answer(State(fake): State<Fake>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> axum::response::Response {
    let token = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").trim_start_matches("Bearer ").to_string();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let path = uri.path_and_query().map(|p| p.to_string()).unwrap_or_default();
    fake.asked.lock().unwrap().push((method.to_string(), path.clone(), token.clone(), body.clone()));
    let vms = json!([
        { "id": "vm-aaa", "name": "web", "status": "ACTIVE", "ip": "10.101.0.2", "cpus": 2, "memMib": 2048, "node": "http://10.100.0.43:8765", "storage": "shared" },
        { "id": "vm-bbb", "name": "db", "status": "SHUTOFF", "ip": "10.101.0.3", "cpus": 1, "memMib": 1024, "ownerAddr": "http://10.100.0.44:8765" },
        { "id": "vm-ccc", "name": "twin", "status": "ACTIVE" },
        { "id": "vm-ddd", "name": "twin", "status": "ACTIVE" },
    ]);
    let refuse = |code: StatusCode, why: &str| (code, Json(json!({ "error": why }))).into_response();
    if path == "/auth/bootstrap" {
        return Json(json!({ "token": "handed-out", "username": "admin", "role": "admin", "expires": "2030-01-01T00:00:00Z" })).into_response();
    }
    if path == "/auth/token" {
        return match (body["username"].as_str(), body["password"].as_str()) {
            (Some("admin"), Some("the right password")) => Json(json!({ "token": "logged-in", "username": "admin", "role": "admin", "expires": "2030-01-01T00:00:00Z" })).into_response(),
            (Some("admin"), _) => refuse(StatusCode::UNAUTHORIZED, "Invalid credentials"),
            (Some("ana"), Some("ana's own password")) => Json(json!({ "token": "ana-in", "username": "ana", "role": "operator", "expires": "2030-01-01T00:00:00Z" })).into_response(),
            (Some("luis"), Some("luis's own password")) => Json(json!({ "token": "looking", "username": "luis", "role": "viewer", "expires": "2030-01-01T00:00:00Z" })).into_response(),
            (Some(_), _) => refuse(StatusCode::UNAUTHORIZED, "Invalid credentials"),
            _ => refuse(StatusCode::BAD_REQUEST, "no name"),
        };
    }
    if token == "expired" {
        return refuse(StatusCode::UNAUTHORIZED, "Invalid or expired token");
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/health") => Json(json!({ "status": "ok", "version": "1.5.0", "demo": false })).into_response(),
        ("GET", "/api/vms") => Json(vms).into_response(),
        ("POST", "/api/vms") => (StatusCode::CREATED, Json(json!({ "id": "vm-new", "name": body["name"], "status": "BOOTING", "ip": "10.101.0.9", "cpus": body["cpus"], "memMib": body["memMib"] }))).into_response(),
        ("POST", "/api/vms/vm-aaa/stop") => Json(json!({ "id": "vm-aaa", "name": "web", "status": "SHUTOFF" })).into_response(),
        ("PUT", "/api/vms/vm-bbb") => Json(json!({ "id": "vm-bbb", "name": "db", "status": "SHUTOFF", "cpus": body["cpus"], "memMib": body["memMib"] })).into_response(),
        ("POST", "/api/vms/vm-bbb/clone") => (StatusCode::CREATED, Json(json!({ "id": "vm-copy", "name": body["name"], "status": "BOOTING" }))).into_response(),
        ("POST", "/api/vms/vm-aaa/pause") | ("POST", "/api/vms/vm-aaa/continue") | ("POST", "/api/vms/vm-aaa/reboot") | ("POST", "/api/vms/vm-aaa/reset") => Json(json!({ "id": "vm-aaa", "name": "web", "status": "ACTIVE" })).into_response(),
        ("GET", "/api/vms/vm-aaa") => Json(json!({ "id": "vm-aaa", "name": "web", "status": "ACTIVE" })).into_response(),
        ("POST", "/api/vms/vm-bbb/start") => refuse(StatusCode::SERVICE_UNAVAILABLE, "the cluster has no majority: nothing can be changed"),
        ("POST", "/api/vms/vm-aaa/move") => Json(json!({ "id": "vm-aaa", "name": "web", "node": "10.100.0.44", "carried": true, "awayMs": 7420 })).into_response(),
        ("POST", "/api/vms/vm-bbb/move") => refuse(StatusCode::CONFLICT, "db is running; stop it first"),
        ("DELETE", "/api/vms/vm-bbb") => StatusCode::NO_CONTENT.into_response(),
        ("POST", "/api/nodes/nodo-2/restart") => Json(json!({ "state": "restarting", "stopping": ["db"], "withoutMajority": false })).into_response(),
        ("POST", "/api/nodes/nodo-2/shutdown") => Json(json!({ "state": "shutting down", "stopping": [], "withoutMajority": false })).into_response(),
        ("POST", "/api/nodes/nodo-1/restart") => refuse(StatusCode::CONFLICT, "this node is in service: empty it first, so that its machines go to the other nodes"),
        ("DELETE", "/api/nodes/nodo-2") => refuse(StatusCode::CONFLICT, "it still has machines whose disk is on it (db)"),
        ("DELETE", "/api/nodes/nodo-2?forget=true") => Json(json!({ "removed": "nodo-2", "forgotten": ["db"] })).into_response(),
        ("GET", "/api/vms/vm-aaa/console") => Json(json!(["one", "two", "three"])).into_response(),
        ("GET", "/api/cluster/members") if !fake.clustered => Json(json!({ "clustered": false })).into_response(),
        ("GET", "/api/cluster/members") => Json(json!({ "clustered": true, "status": { "id": 1, "has_quorum": true, "members": [
            { "id": 1, "addr": "http://10.100.0.43:8765", "leader": true, "voter": true, "responding": true },
            { "id": 2, "addr": "http://10.100.0.44:8765", "leader": false, "voter": true, "responding": false },
        ] } })).into_response(),
        ("GET", "/api/cluster/overlay") => Json(json!({ "on": true, "nodes": [
            { "id": 1, "name": "nodo-1", "overlay": { "state": "up", "address": "10.100.0.43" } },
            { "id": 2, "name": "nodo-2", "overlay": { "state": "up", "address": "10.100.0.44" } },
        ] })).into_response(),
        ("GET", "/api/nodes") => Json(json!([{ "hostname": "nodo-1", "status": "HEALTHY", "cpuCores": 4 }])).into_response(),
        ("POST", "/api/cluster/join") => Json(json!({ "id": 3, "addr": "http://10.100.0.51:8765" })).into_response(),
        ("GET", "/api/cluster/token") => Json(json!({ "joinToken": "caiman1.abc.def@10.100.0.43:8766", "goodFor": "one node, within the hour" })).into_response(),
        ("PUT", "/api/cluster/timing") => Json(json!({ "profile": body["profile"] })).into_response(),
        ("GET", "/api/networks") => Json(json!({ "bridge": "vmbr0", "networks": [{ "name": "lab", "vlan": null, "cidr": "10.100.0.0/24", "machines": 1, "nodes": ["nodo-1", "nodo-2"] }] })).into_response(),
        ("POST", "/api/networks") => (StatusCode::CREATED, Json(json!({ "name": body["name"], "vlan": body["vlan"] }))).into_response(),
        ("GET", p) if p.starts_with("/api/events") => Json(json!({ "unwritten": 0, "events": [
            { "at": "2026-12-07T14:13:32Z", "node": "nodo-3", "level": "info", "vm": "vm-aaa", "vmName": "web", "text": "Running again on this node." },
            { "at": "2026-12-07T14:12:32Z", "node": "nodo-1", "level": "warn", "vm": null, "text": "nodo-2 stopped responding." },
        ] })).into_response(),
        ("GET", "/api/volumes") => Json(json!([
            { "id": "vol-1a2b3c4d", "name": "data", "backend": "shared", "bytes": 10u64 << 30, "serial": "vol-1a2b3c4d", "attachedTo": null, "withMachine": false, "path": "/var/lib/caiman/shared/volumes/vol-1a2b3c4d.img" },
            { "id": "vol-00000001", "name": "web-disk-1", "backend": "local", "bytes": 2u64 << 30, "serial": "disk-1", "attachedTo": "vm-bbb", "attachedName": "db", "nodeName": "nodo-2", "withMachine": true },
            { "id": "vol-00000002", "name": "lv", "backend": "device", "bytes": 1u64 << 30, "serial": "vol-00000002", "nodeName": "nodo-1", "path": "/dev/vg/lv" },
        ])).into_response(),
        ("GET", "/api/volumes/space") => Json(json!({ "diskPct": 100, "places": [
            { "place": "shared store", "totalBytes": 100u64 << 30, "forDisksBytes": 100u64 << 30, "promisedBytes": 25u64 << 30, "leftBytes": 75u64 << 30 },
            { "place": "nodo-1", "totalBytes": 40u64 << 30, "forDisksBytes": 40u64 << 30, "promisedBytes": 12u64 << 30, "leftBytes": 28u64 << 30 },
        ] })).into_response(),
        ("PUT", "/api/drs") => Json(json!({})).into_response(),
        ("GET", "/api/drs") => Json(json!({ "mode": "recommend", "level": "medium", "memoryPct": 100, "vcpusPerCore": 4, "diskPct": 150, "withinPct": 20, "worthPct": 5, "nodes": [] })).into_response(),
        ("POST", "/api/volumes") => (StatusCode::CREATED, Json(json!({ "id": "vol-new00000", "name": body["name"], "backend": body["backend"], "bytes": body["sizeGib"].as_u64().unwrap_or(1) << 30, "serial": "vol-new00000" }))).into_response(),
        ("POST", "/api/volumes/vol-1a2b3c4d/attach") => Json(json!([{ "id": "boot" }, { "id": "vol-1a2b3c4d" }])).into_response(),
        ("POST", "/api/volumes/vol-00000001/detach") => Json(json!([{ "id": "boot" }])).into_response(),
        ("DELETE", "/api/volumes/vol-1a2b3c4d") | ("DELETE", "/api/volumes/vol-00000002") => StatusCode::NO_CONTENT.into_response(),
        ("GET", "/api/auth/me") => Json(json!({ "username": if token == "handed-out" || token == "logged-in" { "admin" } else { "ana" }, "role": "operator", "builtIn": token == "handed-out" || token == "logged-in" })).into_response(),
        ("PUT", "/api/auth/password") => Json(json!({ "changed": true, "token": "ana-anew", "expires": "2030-01-02T00:00:00Z" })).into_response(),
        ("GET", "/api/users") => Json(json!({ "users": [
            { "name": "admin", "role": "admin", "active": true, "builtIn": true, "created": null, "lastLogin": null },
            { "name": "ana", "role": "operator", "active": true, "builtIn": false, "created": "2026-12-16T10:00:00.123Z", "lastLogin": null },
        ] })).into_response(),
        ("POST", "/api/users") => Json(json!({ "name": body["name"], "role": body["role"], "active": true })).into_response(),
        ("PUT", "/api/users/ana") | ("PUT", "/api/users/ana/password") | ("DELETE", "/api/users/ana") => Json(json!({ "name": "ana" })).into_response(),
        _ => refuse(StatusCode::NOT_FOUND, "no such route in the fake"),
    }
}

struct Lab {
    fake: Fake,
    url: String,
    config: std::path::PathBuf,
}

/// What a run printed and how it ended.
struct Ran {
    out: String,
    err: String,
    code: i32,
}

impl Lab {
    fn new(clustered: bool) -> Self {
        let fake = Fake { clustered, ..Fake::default() };
        let (tell, told) = std::sync::mpsc::channel();
        let served = fake.clone();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                tell.send(listener.local_addr().unwrap()).unwrap();
                axum::serve(listener, axum::Router::new().fallback(answer).with_state(served)).await.unwrap();
            });
        });
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("caimanos-cli-test-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        std::fs::create_dir_all(&dir).unwrap();
        Lab { fake, url: format!("http://{}", told.recv().unwrap()), config: dir.join("config.json") }
    }

    fn run_with(&self, args: &[&str], stdin: Option<&str>, env: &[(&str, &str)]) -> Ran {
        use std::io::Write;
        let mut command = Command::new(env!("CARGO_BIN_EXE_caimanos"));
        command.args(args).env("CAIMANOS_API", &self.url).env("CAIMANOS_CONFIG", &self.config).env_remove("CAIMANOS_TOKEN").env_remove("CAIMANOS_PROFILE");
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        // A command refused for how it was written ends without reading
        // what it was sent: that is not a failure of the test.
        match child.stdin.take().unwrap().write_all(stdin.unwrap_or("").as_bytes()) {
            Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => panic!("could not write to the command: {e}"),
            _ => {}
        }
        let done = child.wait_with_output().unwrap();
        Ran { out: String::from_utf8_lossy(&done.stdout).into(), err: String::from_utf8_lossy(&done.stderr).into(), code: done.status.code().unwrap_or(-1) }
    }

    fn run(&self, args: &[&str]) -> Ran {
        self.run_with(args, None, &[])
    }

    /// What the API was asked, leaving out the asking for a token.
    fn asked(&self) -> Vec<Asked> {
        self.fake.asked.lock().unwrap().iter().filter(|a| !a.1.starts_with("/auth/")).cloned().collect()
    }
}

#[test]
fn machines_are_listed_for_people_and_for_programs() {
    let lab = Lab::new(true);
    let table = lab.run(&["vm", "list"]);
    assert_eq!(table.code, 0, "{}", table.err);
    assert!(table.out.lines().next().unwrap().starts_with(" ID"), "{}", table.out);
    assert!(table.out.contains("vm-aaa") && table.out.contains("nodo-1") && table.out.contains("2048"));

    // A program gets what the API said, the node by its address included.
    let json: Value = serde_json::from_str(&lab.run(&["vm", "list", "-o", "json"]).out).unwrap();
    assert_eq!(json.as_array().unwrap().len(), 4);
    assert_eq!(json[0]["node"], "http://10.100.0.43:8765");
    assert!(!table.out.contains("http://") && table.out.contains("nodo-2"), "{}", table.out);
    let nodes = lab.run(&["node", "list"]);
    assert!(nodes.out.contains("nodo-1") && nodes.out.contains("10.100.0.43"), "{}", nodes.out);

    // What a shell script wants: the ids, one a line, and nothing else.
    assert_eq!(lab.run(&["vm", "list", "-o", "value", "-c", "id"]).out, "vm-aaa\nvm-bbb\nvm-ccc\nvm-ddd\n");
    assert_eq!(lab.run(&["vm", "show", "db", "-o", "value", "-c", "ip,status"]).out, "10.101.0.3 SHUTOFF\n");
}

#[test]
fn a_machine_is_meant_by_its_id_or_by_its_name() {
    let lab = Lab::new(true);
    assert!(lab.run(&["vm", "show", "web"]).out.contains("vm-aaa"));
    assert!(lab.run(&["vm", "show", "vm-bbb"]).out.contains("db"));
    let none = lab.run(&["vm", "show", "ghost"]);
    assert_eq!((none.code, none.out.as_str()), (5, ""));
    assert!(none.err.contains("no machine with the id or name \"ghost\""));
    // Two machines of one name: the user is told to say which, and nothing is done.
    let two = lab.run(&["vm", "stop", "twin"]);
    assert_eq!(two.code, 2);
    assert!(two.err.contains("vm-ccc, vm-ddd"));
    assert!(lab.asked().iter().all(|a| a.0 == "GET"));
}

#[test]
fn creating_sends_what_was_said_and_shows_what_was_made() {
    let lab = Lab::new(true);
    let made = lab.run(&["vm", "create", "api-1", "--cpus", "2", "--memory", "4G", "--network", "lab", "--firmware"]);
    assert_eq!(made.code, 0, "{}", made.err);
    assert!(made.out.contains("Created api-1 (vm-new)") && made.out.contains("10.101.0.9"));
    let (method, path, _, body) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str()), ("POST", "/api/vms"));
    assert_eq!(body, json!({ "name": "api-1", "cpus": 2, "memMib": 4096, "network": "lab", "firmware": "default" }));
    // Asked for JSON, a program gets the machine and no sentence before it.
    let json: Value = serde_json::from_str(&lab.run(&["vm", "create", "api-2", "-o", "json"]).out).unwrap();
    assert_eq!(json["id"], "vm-new");
}

#[test]
fn the_power_commands_ask_for_what_they_say() {
    let lab = Lab::new(true);
    for (command, route, said) in [("pause", "pause", "Paused web"), ("continue", "continue", "Continued web"), ("resume", "continue", "Continued web"), ("reboot", "reboot", "to be started again")] {
        let done = lab.run(&["vm", command, "web"]);
        assert_eq!(done.code, 0, "{command}: {}", done.err);
        assert!(done.out.contains(said), "{command}: {}", done.out);
        let (method, path, _, _) = lab.asked().pop().unwrap();
        assert_eq!((method.as_str(), path), ("POST", format!("/api/vms/vm-aaa/{route}")));
    }
    // A reset loses what the guest had not written: not without a yes.
    assert_eq!(lab.run(&["vm", "reset", "web"]).code, 2);
    assert!(lab.asked().iter().all(|a| !a.1.ends_with("/reset")));
    assert_eq!(lab.run(&["vm", "reset", "web", "--yes"]).code, 0);
    // Asked to wait for a machine that does not switch itself off: said so, with the code for "not now".
    let waited = lab.run(&["vm", "stop", "web", "--wait", "1"]);
    assert_eq!(waited.code, 6, "{}", waited.err);
    assert!(waited.err.contains("still running"));
}

#[test]
fn a_running_machine_moved_says_how_long_it_was_away() {
    let lab = Lab::new(true);
    let moved = lab.run(&["vm", "move", "web", "--to", "nodo-2"]);
    assert_eq!(moved.code, 0, "{}", moved.err);
    assert!(moved.out.contains("Moved web (vm-aaa) to nodo-2 while running. It was away 7.4 s."), "{}", moved.out);
}

#[test]
fn a_stopped_machine_is_resized_and_cloned() {
    let lab = Lab::new(true);
    let set = lab.run(&["vm", "set", "db", "--cpus", "4", "--memory", "8G"]);
    assert_eq!(set.code, 0, "{}", set.err);
    let (method, path, _, body) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str()), ("PUT", "/api/vms/vm-bbb"));
    assert_eq!(body, json!({ "cpus": 4, "memMib": 8192 }));
    // Nothing to change is the user's mistake, and the API is not asked.
    assert_eq!(lab.run(&["vm", "set", "db"]).code, 2);
    // Its name and the devices its system sees go the same way, and only
    // what was named is sent.
    let set = lab.run(&["vm", "set", "db", "--name", "db main", "--net-model", "e1000", "--disk-bus", "nvme"]);
    assert_eq!(set.code, 0, "{}", set.err);
    let (method, path, _, body) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str()), ("PUT", "/api/vms/vm-bbb"));
    assert_eq!(body, json!({ "name": "db main", "netModel": "e1000", "diskBus": "nvme" }));
    assert_eq!(lab.run(&["vm", "set", "db", "--disk-bus", "ide"]).code, 2);
    // Its network and its address too.
    let set = lab.run(&["vm", "set", "db", "--network", "lab", "--ip", "10.9.0.7"]);
    assert_eq!(set.code, 0, "{}", set.err);
    assert_eq!(lab.asked().pop().unwrap().3, json!({ "network": "lab", "ip": "10.9.0.7" }));
    let set = lab.run(&["vm", "set", "db", "--ip", "auto"]);
    assert_eq!(set.code, 0, "{}", set.err);
    assert_eq!(lab.asked().pop().unwrap().3, json!({ "ip": "auto" }));

    let cloned = lab.run(&["vm", "clone", "db", "--name", "db-2"]);
    assert_eq!(cloned.code, 0, "{}", cloned.err);
    assert!(cloned.out.contains("Cloned db (vm-bbb) as db-2 (vm-copy)"), "{}", cloned.out);
    let (_, path, _, body) = lab.asked().pop().unwrap();
    assert_eq!((path.as_str(), body), ("/api/vms/vm-bbb/clone", json!({ "name": "db-2" })));
}

#[test]
fn a_node_is_restarted_switched_off_and_taken_out() {
    let lab = Lab::new(true);
    // None of the three without a yes.
    for refused in [lab.run(&["node", "restart", "nodo-2"]), lab.run(&["node", "shutdown", "nodo-2"]), lab.run(&["node", "remove", "nodo-2"])] {
        assert_eq!(refused.code, 2);
        assert!(refused.err.contains("--yes"));
    }
    assert!(lab.asked().iter().all(|a| !a.1.starts_with("/api/nodes/nodo-2")));

    let restarted = lab.run(&["node", "restart", "nodo-2", "--yes"]);
    assert_eq!(restarted.code, 0, "{}", restarted.err);
    assert!(restarted.out.contains("nodo-2 is restarting. Shutting down first: db."), "{}", restarted.out);
    assert!(restarted.out.contains("node resume nodo-2"), "{}", restarted.out);
    let (method, path, _, body) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str(), body), ("POST", "/api/nodes/nodo-2/restart", json!({ "force": false })));

    let off = lab.run(&["node", "shutdown", "nodo-2", "--force", "--yes"]);
    assert_eq!(off.code, 0, "{}", off.err);
    assert!(off.out.contains("nodo-2 is shutting down. No machine was running on it. It has to be switched on by hand."), "{}", off.out);
    let (_, path, _, body) = lab.asked().pop().unwrap();
    assert_eq!((path.as_str(), body), ("/api/nodes/nodo-2/shutdown", json!({ "force": true })));

    // What the API refuses is said as it said it.
    let no = lab.run(&["node", "restart", "nodo-1", "--yes"]);
    assert_ne!(no.code, 0);
    assert!(no.err.contains("empty it first"), "{}", no.err);

    let no = lab.run(&["node", "remove", "nodo-2", "--yes"]);
    assert_ne!(no.code, 0);
    assert!(no.err.contains("disk is on it"), "{}", no.err);
    let gone = lab.run(&["node", "rm", "nodo-2", "--forget-machines", "--yes"]);
    assert_eq!(gone.code, 0, "{}", gone.err);
    assert!(gone.out.contains("nodo-2 is out of the cluster. Taken out of the record with it: db."), "{}", gone.out);
    let (method, path, _, _) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str()), ("DELETE", "/api/nodes/nodo-2?forget=true"));
}

#[test]
fn what_cannot_be_undone_needs_a_yes() {
    let lab = Lab::new(true);
    // No terminal and no --yes: refused before the API hears of it.
    let refused = lab.run(&["vm", "delete", "db"]);
    assert_eq!(refused.code, 2);
    assert!(refused.err.contains("--yes"));
    assert!(lab.asked().iter().all(|a| a.0 != "DELETE"));

    let done = lab.run(&["vm", "delete", "db", "--yes"]);
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(done.out.contains("Deleted db (vm-bbb)"));
    assert!(lab.asked().iter().any(|a| a.0 == "DELETE" && a.1 == "/api/vms/vm-bbb"));
}

#[test]
fn the_exit_code_says_what_kind_of_trouble_it_was() {
    let lab = Lab::new(true);
    let no_majority = lab.run(&["vm", "start", "db"]);
    assert_eq!(no_majority.code, 6);
    assert!(no_majority.err.contains("no majority"));
    let conflict = lab.run(&["vm", "move", "db", "--to", "nodo-3"]);
    assert_eq!(conflict.code, 6);
    assert!(conflict.err.contains("stop it first"));

    let nobody = lab.run_with(&["vm", "list"], None, &[("CAIMANOS_API", "http://127.0.0.1:1")]);
    assert_eq!(nobody.code, 3);
    assert!(nobody.err.contains("cannot reach the API at http://127.0.0.1:1"));

    let expired = lab.run_with(&["vm", "list"], None, &[("CAIMANOS_TOKEN", "expired")]);
    assert_eq!(expired.code, 4);
    assert!(expired.err.contains("caimanos auth login"));

    assert_eq!(lab.run(&["vm", "create", "x", "--memory", "lots"]).code, 2);
    assert_eq!(lab.run(&["no-such-command"]).code, 2);
    assert_eq!(lab.run(&["--help"]).code, 0);
}

#[test]
fn with_no_token_one_is_asked_for_and_a_given_one_is_used_as_it_is() {
    let lab = Lab::new(true);
    lab.run(&["vm", "list", "-o", "json"]);
    assert_eq!(lab.asked()[0].2, "handed-out");
    lab.run_with(&["vm", "list", "-o", "json"], None, &[("CAIMANOS_TOKEN", "from-the-cmp")]);
    assert_eq!(lab.asked()[1].2, "from-the-cmp");
    lab.run(&["vm", "list", "-o", "json", "--token", "on-the-line"]);
    assert_eq!(lab.asked()[2].2, "on-the-line");
    // And a program is answered with one question to the API, not two.
    assert_eq!(lab.asked().len(), 3);
}

#[test]
fn logging_in_keeps_the_token_for_the_next_commands() {
    let lab = Lab::new(true);
    let wrong = lab.run_with(&["auth", "login", "--password-stdin"], Some("a wrong password\n"), &[]);
    assert_eq!(wrong.code, 4);
    assert!(!lab.config.exists());

    let right = lab.run_with(&["auth", "login", "--password-stdin"], Some("the right password\n"), &[]);
    assert_eq!(right.code, 0, "{}", right.err);
    assert!(right.out.contains("as admin (admin)"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&lab.config).unwrap().permissions().mode() & 0o777, 0o600);
    }
    lab.run(&["vm", "list"]);
    assert_eq!(lab.asked().last().unwrap().2, "logged-in");
    assert_eq!(lab.run(&["auth", "token"]).out, "logged-in\n");
    assert!(lab.run(&["auth", "whoami"]).out.contains("admin"));

    // The saved token is for that API: talking to another, it is not sent.
    let other = Lab::new(true);
    let elsewhere = lab.run_with(&["vm", "list"], None, &[("CAIMANOS_API", &other.url)]);
    assert_eq!(elsewhere.code, 0);
    assert_eq!(other.asked()[0].2, "handed-out");

    lab.run(&["auth", "logout"]);
    lab.run(&["vm", "list"]);
    assert_eq!(lab.asked().last().unwrap().2, "handed-out");
    assert_eq!(lab.run(&["auth", "token"]).code, 4);
}

#[test]
fn a_user_logs_in_with_their_own_password_and_is_told_their_role() {
    let lab = Lab::new(true);
    let looked = lab.run_with(&["auth", "login", "--username", "luis", "--password-stdin"], Some("luis's own password\n"), &[]);
    assert_eq!(looked.code, 0, "{}", looked.err);
    assert!(looked.out.contains("read-only"), "{}", looked.out);
    let runs = lab.run_with(&["auth", "login", "--username", "ana", "--password-stdin"], Some("ana's own password\n"), &[]);
    assert!(runs.out.contains("as ana (operator)") && runs.out.contains("runs machines"), "{}", runs.out);
    // A name nobody has, or a wrong password: nothing.
    assert_eq!(lab.run_with(&["auth", "login", "--username", "zoe", "--password-stdin"], Some("\n"), &[]).code, 4);
}

#[test]
fn users_are_listed_added_changed_and_removed() {
    let lab = Lab::new(true);
    let table = lab.run(&["user", "list"]);
    assert_eq!(table.code, 0, "{}", table.err);
    assert!(table.out.contains("admin") && table.out.contains("ana") && table.out.contains("operator") && table.out.contains("2026-12-16 10:00:00"), "{}", table.out);

    let added = lab.run_with(&["user", "add", "eva", "--role", "viewer", "--password-stdin"], Some("a password for eva\n"), &[]);
    assert_eq!(added.code, 0, "{}", added.err);
    let (method, path, _, body) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str(), body), ("POST", "/api/users", json!({ "name": "eva", "role": "viewer", "password": "a password for eva" })));
    // A role there is not: the API is not asked.
    let before = lab.asked().len();
    assert_eq!(lab.run_with(&["user", "add", "eva", "--role", "boss", "--password-stdin"], Some("x\n"), &[]).code, 2);
    assert_eq!(lab.asked().len(), before);

    for (args, sent) in [
        (vec!["user", "role", "ana", "admin"], json!({ "role": "admin" })),
        (vec!["user", "disable", "ana"], json!({ "active": false })),
        (vec!["user", "enable", "ana"], json!({ "active": true })),
    ] {
        assert_eq!(lab.run(&args).code, 0, "{args:?}");
        let (method, path, _, body) = lab.asked().pop().unwrap();
        assert_eq!((method.as_str(), path.as_str(), body), ("PUT", "/api/users/ana", sent), "{args:?}");
    }
    assert_eq!(lab.run_with(&["user", "passwd", "ana", "--password-stdin"], Some("another for ana\n"), &[]).code, 0);
    let (method, path, _, body) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str(), body), ("PUT", "/api/users/ana/password", json!({ "password": "another for ana" })));
    assert_eq!(lab.run(&["user", "rm", "ana"]).code, 0);
    let (method, path, _, _) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str()), ("DELETE", "/api/users/ana"));
}

#[test]
fn one_s_own_password_is_changed_and_the_new_session_kept() {
    let lab = Lab::new(true);
    lab.run_with(&["auth", "login", "--username", "ana", "--password-stdin"], Some("ana's own password\n"), &[]);
    let changed = lab.run_with(&["auth", "passwd", "--password-stdin"], Some("ana's own password\nana's next password\n"), &[]);
    assert_eq!(changed.code, 0, "{}", changed.err);
    let (method, path, token, body) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str(), token.as_str()), ("PUT", "/api/auth/password", "ana-in"));
    assert_eq!(body, json!({ "current": "ana's own password", "password": "ana's next password" }));
    // What comes next goes with the session the API gave.
    lab.run(&["vm", "list"]);
    assert_eq!(lab.asked().last().unwrap().2, "ana-anew");
    // The token is kept, never printed.
    let as_json = lab.run_with(&["auth", "passwd", "--password-stdin", "-o", "json"], Some("x\ny\n"), &[]);
    assert!(!as_json.out.contains("ana-anew"), "{}", as_json.out);
}

#[test]
fn the_cluster_is_shown_with_who_is_not_answering() {
    let lab = Lab::new(true);
    let status = lab.run(&["cluster", "status"]);
    assert_eq!(status.code, 0, "{}", status.err);
    assert!(status.out.starts_with("2 members, 1 not answering."));
    assert!(status.out.contains("nodo-2") && status.out.contains("http://10.100.0.44:8765"));

    let token = lab.run(&["cluster", "token"]);
    assert!(token.out.starts_with("caiman1.abc.def@10.100.0.43:8766\n"));
    assert_eq!(lab.run(&["cluster", "token", "-o", "value", "-c", "joinToken"]).out, "caiman1.abc.def@10.100.0.43:8766\n");

    // The token of a join is what the API is handed, and never the session
    // the command comes in with: the two were once taken for one another.
    let joined = lab.run(&["cluster", "join", "--addr", "http://10.100.0.51:8765", "--token", "caiman1.abc.def@10.100.0.43:8766"]);
    assert_eq!(joined.code, 0, "{}", joined.err);
    let (method, path, session, body) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str()), ("POST", "/api/cluster/join"));
    assert_eq!(session, "handed-out");
    assert_eq!(body, json!({ "addr": "http://10.100.0.51:8765", "joinToken": "caiman1.abc.def@10.100.0.43:8766" }));
    // With a session in the surroundings, that one is not sent as the token of the join.
    let none = lab.run_with(&["cluster", "join", "--addr", "http://10.100.0.51:8765"], None, &[("CAIMANOS_TOKEN", "a-session")]);
    assert_eq!(none.code, 2, "{}", none.err);
    assert!(none.err.contains("--token"), "{}", none.err);

    assert_eq!(lab.run(&["cluster", "timing", "set", "Fast"]).code, 0);
    assert_eq!(lab.asked().last().unwrap().3, json!({ "profile": "fast" }));
    assert_eq!(lab.run(&["cluster", "timing", "set", "instant"]).code, 2);

    // A node alone is not an error to list, but there is no cluster to show.
    let alone = Lab::new(false);
    let none = alone.run(&["cluster", "status"]);
    assert_eq!(none.code, 6);
    assert!(none.err.contains("not in a cluster"));
}

#[test]
fn networks_events_logs_and_ping() {
    let lab = Lab::new(true);
    assert!(lab.run(&["network", "list"]).out.contains("10.100.0.0/24"));
    assert_eq!(lab.run(&["network", "create", "v20", "--vlan", "20"]).code, 0);
    assert_eq!(lab.asked().last().unwrap().3, json!({ "name": "v20", "vlan": 20 }));

    // Oldest first, whatever order the API gives them in.
    let events = lab.run(&["events"]);
    let (first, second) = (events.out.find("stopped responding").unwrap(), events.out.find("Running again").unwrap());
    assert!(first < second, "{}", events.out);
    assert!(events.out.contains("2026-12-07 14:12:32 "), "{}", events.out);
    lab.run(&["vm", "history", "web", "-n", "5"]);
    assert_eq!(lab.asked().last().unwrap().1, "/api/events?limit=5&vm=vm-aaa");

    assert_eq!(lab.run(&["vm", "log", "web", "-n", "2"]).out, "two\nthree\n");
    let ping = lab.run(&["ping"]);
    assert!(ping.out.contains("answers in") && ping.out.contains("1.5.0"));
}

#[test]
fn profiles_say_which_api_and_the_short_name_is_the_same_program() {
    let lab = Lab::new(true);
    assert_eq!(lab.run_with(&["config", "set", &lab.url, "--name", "lab"], None, &[("CAIMANOS_API", "")]).code, 0);
    assert_eq!(lab.run(&["config", "set", "10.0.0.1:8765"]).code, 2);
    assert_eq!(lab.run(&["config", "use", "nowhere"]).code, 5);
    assert!(lab.run(&["config", "list"]).out.contains("lab"));
    // With the profile in use and no address given, that is the API talked to.
    assert_eq!(lab.run(&["config", "use", "lab"]).code, 0);
    assert_eq!(lab.run_with(&["ping"], None, &[("CAIMANOS_API", "")]).code, 0);

    let short = Command::new(env!("CARGO_BIN_EXE_caiman")).args(["ping", "-o", "json"]).env("CAIMANOS_API", &lab.url).env("CAIMANOS_CONFIG", &lab.config).output().unwrap();
    assert!(short.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&short.stdout).unwrap()["status"], "ok");
}

#[test]
fn volumes_are_made_attached_detached_and_deleted() {
    let lab = Lab::new(true);
    let table = lab.run(&["volume", "list"]);
    assert_eq!(table.code, 0, "{}", table.err);
    assert!(table.out.contains("vol-1a2b3c4d") && table.out.contains("10 GiB") && table.out.contains("db") && table.out.contains("nodo-2"), "{}", table.out);
    assert!(lab.run(&["volume", "show", "web-disk-1"]).out.contains("/dev/disk/by-id/virtio-disk-1"));

    let made = lab.run(&["volume", "create", "logs", "--backend", "local", "--size", "5G", "--node", "nodo-2"]);
    assert_eq!(made.code, 0, "{}", made.err);
    assert!(made.out.contains("Made the volume logs (vol-new00000)"), "{}", made.out);
    let (method, path, _, body) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str(), body), ("POST", "/api/volumes", json!({ "name": "logs", "backend": "local", "sizeGib": 5, "node": "nodo-2" })));
    // Said wrong: the API is not asked.
    let before = lab.asked().len();
    assert_eq!(lab.run(&["volume", "create", "logs", "--size", "5G"]).code, 2);
    assert_eq!(lab.asked().len(), before);

    // Attached by names, sent by ids.
    let attached = lab.run(&["volume", "attach", "data", "--to", "db"]);
    assert_eq!(attached.code, 0, "{}", attached.err);
    assert!(attached.out.contains("/dev/disk/by-id/virtio-vol-1a2b3c4d"), "{}", attached.out);
    let (method, path, _, body) = lab.asked().pop().unwrap();
    assert_eq!((method.as_str(), path.as_str(), body), ("POST", "/api/volumes/vol-1a2b3c4d/attach", json!({ "vm": "vm-bbb" })));
    let detached = lab.run(&["volume", "detach", "web-disk-1"]);
    assert!(detached.out.contains("Detached web-disk-1 (vol-00000001) from db. The volume is kept."), "{}", detached.out);

    // Deleting needs a yes; a device is only forgotten.
    assert_eq!(lab.run(&["volume", "delete", "data"]).code, 2);
    assert!(lab.asked().iter().all(|a| a.0 != "DELETE"));
    assert!(lab.run(&["volume", "delete", "data", "--yes"]).out.contains("Deleted the volume data"));
    assert!(lab.run(&["volume", "rm", "lv", "--yes"]).out.contains("Forgot the volume lv"));
    assert_eq!(lab.run(&["volume", "show", "ghost"]).code, 5);
}

#[test]
fn disk_space_is_shown_and_its_limit_set() {
    let lab = Lab::new(true);
    let space = lab.run(&["volume", "space"]);
    assert_eq!(space.code, 0, "{}", space.err);
    assert!(space.out.contains("up to 100 %") && space.out.contains("shared store") && space.out.contains("75 GiB") && space.out.contains("nodo-1") && space.out.contains("28 GiB"), "{}", space.out);
    let set = lab.run(&["drs", "set", "--disk-pct", "150"]);
    assert_eq!(set.code, 0, "{}", set.err);
    assert!(set.out.contains("Disk promised up to 150 %"), "{}", set.out);
    let put = lab.asked().into_iter().find(|a| a.0 == "PUT").unwrap();
    assert_eq!((put.1.as_str(), put.3), ("/api/drs", json!({ "diskPct": 150 })));
}
