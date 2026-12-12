//! The MCP server through a real rmcp client (#26): list the tools, edit, read, conflict with a
//! person's change, undo.

use std::path::{Path, PathBuf};

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation,
};
use rmcp::service::{RoleClient, RunningService};
use rmcp::{ServiceError, ServiceExt};
use serde_json::{Value, json};
use tandemcut_core::{Actor, Op, Session};
use tandemcut_mcp::{Options, Server};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("tandemcut-mcp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn path(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type Client = RunningService<RoleClient, ClientConfig>;

/// A client named `test-agent` connected to a server running in `dir`.
async fn connect(dir: &Path) -> Client {
    let (server_io, client_io) = tokio::io::duplex(1 << 16);
    let server = Server::new(Options {
        dir: dir.to_owned(),
        project: None,
        actor: None,
    });
    tokio::spawn(async move {
        if let Ok(running) = server.serve(server_io).await {
            let _ = running.waiting().await;
        }
    });
    ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("test agent", "1.0"),
    )
    .serve(client_io)
    .await
    .unwrap()
}

async fn call(client: &Client, name: &str, args: Value) -> CallToolResult {
    let Value::Object(args) = args else {
        panic!("arguments must be an object")
    };
    client
        .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(args))
        .await
        .unwrap()
}

fn text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn data(result: &CallToolResult) -> Value {
    result.structured_content.clone().unwrap()
}

/// Calls a tool that must succeed and returns its structured result.
async fn ok(client: &Client, name: &str, args: Value) -> Value {
    let result = call(client, name, args).await;
    assert_ne!(result.is_error, Some(true), "{name}: {}", text(&result));
    data(&result)
}

/// A project with one video track `t_1` holding clip `c_1` of asset `a_talk`, made by the agent.
async fn talk(client: &Client) -> u64 {
    ok(
        client,
        "new_project",
        json!({"name": "film", "preset": "horizontal"}),
    )
    .await;
    ok(
        client,
        "add_asset",
        json!({"asset": {"id": "a_talk", "kind": "video", "path": "media/talk.mp4"}}),
    )
    .await;
    ok(
        client,
        "add_track",
        json!({"track": {"kind": "video", "name": "Main"}}),
    )
    .await;
    let added = ok(
        client,
        "add_clip",
        json!({"track": "t_1", "clip": {"asset": "a_talk", "start": 0, "in": 12.5, "out": 64.2}}),
    )
    .await;
    assert_eq!(added["created_ids"], json!(["c_1"]));
    added["rev"].as_u64().unwrap()
}

#[tokio::test]
async fn lists_every_edit_and_read_tool_with_a_schema() {
    let scratch = Scratch::new("list");
    let client = connect(&scratch.0).await;
    let tools = client.list_all_tools().await.unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for op in tandemcut_mcp::OP_TOOLS {
        assert!(names.contains(op), "{op} is missing");
    }
    for read in [
        "apply_batch",
        "summary",
        "get_project",
        "history",
        "undo",
        "redo",
    ] {
        assert!(names.contains(&read), "{read} is missing");
    }
    for tool in &tools {
        let schema = Value::Object((*tool.input_schema).clone());
        assert_eq!(schema["type"], "object", "{}", tool.name);
        assert!(
            tool.description
                .as_deref()
                .unwrap_or_default()
                .contains("Example"),
            "{} has no example",
            tool.name
        );
        // Every $ref points into the tool's own $defs.
        let raw = schema.to_string();
        for part in raw.split("\"$ref\":\"#/$defs/").skip(1) {
            let name = &part[..part.find('"').unwrap()];
            assert!(schema["$defs"].get(name).is_some(), "{}: {name}", tool.name);
        }
    }
    let set_clip = tools.iter().find(|t| t.name == "set_clip").unwrap();
    let props = set_clip.input_schema["properties"].as_object().unwrap();
    assert!(props.contains_key("volume") && props.contains_key("base"));
    assert!(!props.contains_key("prune"));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn edits_are_logged_under_the_client_name_and_show_in_the_summary() {
    let scratch = Scratch::new("edit");
    let client = connect(&scratch.0).await;
    let rev = talk(&client).await;
    let summary = call(&client, "summary", json!({})).await;
    let summary_text = text(&summary);
    assert!(summary_text.contains("c_1"), "{summary_text}");
    assert!(summary_text.contains("agent:test-agent"), "{summary_text}");
    assert_eq!(data(&summary)["rev"], json!(rev));

    let clip = ok(&client, "get_project", json!({"id": "c_1"})).await;
    assert_eq!(clip["rev"], json!(rev));
    let one = text(&call(&client, "get_project", json!({"id": "c_1"})).await);
    let one: Value = serde_json::from_str(&one).unwrap();
    assert_eq!(one["track"], "t_1");
    assert_eq!(one["clip"]["out"], json!(64.2));

    let missing = call(&client, "get_project", json!({"id": "c_99"})).await;
    assert_eq!(missing.is_error, Some(true));
    assert_eq!(data(&missing)["error"]["code"], "NOT_FOUND");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_stale_edit_is_a_conflict_that_shows_the_other_change() {
    let scratch = Scratch::new("conflict");
    let client = connect(&scratch.0).await;
    let rev = talk(&client).await;

    // The person turns the clip down in the app.
    let mut app = Session::open(scratch.path("film.tandem.json"), Actor::App).unwrap();
    let theirs = app
        .apply(
            vec![Op::from_parts("set_clip", &json!({"id": "c_1", "volume": 0.2})).unwrap()],
            rev,
        )
        .unwrap();

    // The agent, still at its old revision, sets the volume too.
    let stale = call(
        &client,
        "set_clip",
        json!({"id": "c_1", "volume": 0.9, "base": rev}),
    )
    .await;
    assert_eq!(stale.is_error, Some(true));
    let error = &data(&stale)["error"];
    assert_eq!(error["code"], "CONFLICT");
    assert_eq!(error["theirs"][0]["by"], "human:app");
    assert_eq!(error["theirs"][0]["rev"], json!(theirs.rev));
    let explained = text(&stale);
    assert!(explained.contains("changed by"), "{explained}");
    assert!(explained.contains("human:app"), "{explained}");

    // Nothing was overwritten.
    let clip: Value = serde_json::from_str(&text(
        &call(&client, "get_project", json!({"id": "c_1"})).await,
    ))
    .unwrap();
    assert_eq!(clip["clip"]["volume"], json!(0.2));

    // An edit of something else at the old revision still applies.
    ok(
        &client,
        "trim_clip",
        json!({"id": "c_1", "out": 60, "base": rev}),
    )
    .await;
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_batch_is_one_change_and_undo_this_takes_back_the_session() {
    let scratch = Scratch::new("undo");
    let path = scratch.path("film.tandem.json");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    let before_batch = std::fs::read_to_string(&path).unwrap();

    let batch = ok(
        &client,
        "apply_batch",
        json!({"ops": [
            {"op": "split_clip", "args": {"id": "c_1", "at": 20}},
            {"op": "set_clip", "args": {"id": "c_2", "volume": 0.5}}
        ]}),
    )
    .await;
    assert_eq!(batch["created_ids"], json!(["c_2"]));

    // One undo takes back both; the split comes back as the three steps that rejoin c_1.
    let undone = ok(&client, "undo", json!({})).await;
    let ops: Vec<&str> = undone["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["op"].as_str().unwrap())
        .collect();
    assert_eq!(ops, ["set_clip", "remove_clip", "remove_clip", "add_clip"]);
    let after_undo: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let mut expected: Value = serde_json::from_str(&before_batch).unwrap();
    expected["rev"] = after_undo["rev"].clone();
    expected["head"] = after_undo["head"].clone();
    assert_eq!(after_undo, expected);

    ok(&client, "redo", json!({})).await;
    ok(&client, "undo", json!({"session": "this"})).await;
    let empty = text(&call(&client, "summary", json!({})).await);
    assert!(empty.contains("0 assets"), "{empty}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn undo_refuses_when_the_person_changed_the_same_thing() {
    let scratch = Scratch::new("undo-conflict");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    let agent = ok(&client, "set_clip", json!({"id": "c_1", "volume": 0.5})).await;

    let mut app = Session::open(scratch.path("film.tandem.json"), Actor::App).unwrap();
    let rev = agent["rev"].as_u64().unwrap();
    let theirs = app
        .apply(
            vec![Op::from_parts("set_clip", &json!({"id": "c_1", "volume": 0.3})).unwrap()],
            rev,
        )
        .unwrap();

    let refused = call(&client, "undo", json!({"by": "agent"})).await;
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(data(&refused)["error"]["code"], "CONFLICT");
    let explained = text(&refused);
    assert!(
        explained.contains(&format!("Undo #{} first, or keep both", theirs.rev)),
        "{explained}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn bad_input_and_locked_tracks_are_tool_errors() {
    let scratch = Scratch::new("errors");
    let client = connect(&scratch.0).await;

    let no_project = call(&client, "summary", json!({})).await;
    assert_eq!(data(&no_project)["error"]["code"], "NO_PROJECT");
    assert!(text(&no_project).contains("new_project"));

    talk(&client).await;
    let pruned = call(&client, "remove_clip", json!({"id": "c_1", "prune": true})).await;
    assert_eq!(data(&pruned)["error"]["code"], "BAD_INPUT");

    let typo = call(&client, "trim_clip", json!({"id": "c_1", "out": "soon"})).await;
    assert_eq!(typo.is_error, Some(true));

    ok(&client, "set_track", json!({"id": "t_1", "locked": true})).await;
    let locked = call(&client, "trim_clip", json!({"id": "c_1", "out": 50})).await;
    assert_eq!(data(&locked)["error"]["code"], "TRACK_LOCKED");
    assert!(text(&locked).contains("ask them"));

    let unknown = client
        .call_tool(CallToolRequestParams::new("delete_everything"))
        .await;
    assert!(matches!(unknown, Err(ServiceError::McpError(_))));
    client.cancel().await.unwrap();
}

/// A person's change through the app, made against the file as it is now.
fn person(dir: &Scratch, op: &str, args: Value) -> u64 {
    let mut app = Session::open(dir.path("film.tandem.json"), Actor::App).unwrap();
    let rev = app.project().rev;
    app.apply(vec![Op::from_parts(op, &args).unwrap()], rev)
        .unwrap()
        .rev
}

#[tokio::test]
async fn without_base_an_edit_is_checked_against_what_the_agent_read() {
    let scratch = Scratch::new("seen");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    ok(&client, "summary", json!({})).await;

    // The person trims c_1 after the agent read the project.
    let theirs = person(&scratch, "trim_clip", json!({"id": "c_1", "out": 50}));

    // An edit of something else still applies, but it does not count as reading their change.
    ok(&client, "set_track", json!({"id": "t_1", "name": "Talk"})).await;
    let stale = call(&client, "trim_clip", json!({"id": "c_1", "out": 40})).await;
    assert_eq!(
        data(&stale)["error"]["code"],
        "CONFLICT",
        "{}",
        text(&stale)
    );
    assert_eq!(data(&stale)["error"]["theirs"][0]["rev"], json!(theirs));

    // Retrying without reading again is still a conflict.
    let retry = call(&client, "trim_clip", json!({"id": "c_1", "out": 40})).await;
    assert_eq!(data(&retry)["error"]["code"], "CONFLICT");
    let clip: Value = serde_json::from_str(&text(
        &call(&client, "get_project", json!({"id": "c_1"})).await,
    ))
    .unwrap();
    assert_eq!(clip["clip"]["out"].as_f64(), Some(50.0));

    // After reading, the agent decides again and the edit applies.
    ok(&client, "trim_clip", json!({"id": "c_1", "out": 40})).await;
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn an_edit_needs_a_base_until_the_agent_has_read_the_project() {
    let scratch = Scratch::new("read-first");
    let path = scratch.path("film.tandem.json");
    let project = tandemcut_core::Project::new(tandemcut_core::Preset::Square, 30.0);
    tandemcut_core::write_new_file(&path, &project).unwrap();
    let client = connect(&scratch.0).await;
    let blind = call(&client, "add_track", json!({"track": {"kind": "video"}})).await;
    assert_eq!(data(&blind)["error"]["code"], "READ_FIRST");
    ok(
        &client,
        "add_track",
        json!({"track": {"kind": "video"}, "base": 0}),
    )
    .await;
    ok(&client, "add_track", json!({"track": {"kind": "audio"}})).await;
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn undo_lists_only_what_it_took_back() {
    let scratch = Scratch::new("undo-list");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    ok(
        &client,
        "apply_batch",
        json!({"ops": [
            {"op": "set_clip", "args": {"id": "c_1", "volume": 0.5}},
            {"op": "add_marker", "args": {"marker": {"time": 3}}}
        ]}),
    )
    .await;
    person(&scratch, "add_track", json!({"track": {"kind": "audio"}}));

    let undone = ok(&client, "undo", json!({"session": "this"})).await;
    let changes = undone["changes"].as_array().unwrap();
    // The batch was two records and talk() made three; the person's track is not among them.
    assert_eq!(changes.len(), 5, "{undone}");
    assert!(
        changes.iter().all(|c| c["by"] == "agent:test-agent"),
        "{undone}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn open_project_only_opens_project_files_in_the_server_folder() {
    let scratch = Scratch::new("open");
    let inner = scratch.path("inner");
    std::fs::create_dir_all(&inner).unwrap();
    let project = tandemcut_core::Project::new(tandemcut_core::Preset::Square, 30.0);
    tandemcut_core::write_new_file(&scratch.path("outside.tandem.json"), &project).unwrap();
    tandemcut_core::write_new_file(&inner.join("film.tandem.json"), &project).unwrap();
    std::fs::write(inner.join("notes.json"), "{}").unwrap();
    let client = connect(&inner).await;

    for path in [
        "../outside.tandem.json",
        scratch.path("outside.tandem.json").to_str().unwrap(),
        "notes.json",
        "missing.tandem.json",
    ] {
        let refused = call(&client, "open_project", json!({"path": path})).await;
        assert_eq!(refused.is_error, Some(true), "{path}");
    }
    let names: Vec<String> = std::fs::read_dir(&scratch.0)
        .unwrap()
        .chain(std::fs::read_dir(&inner).unwrap())
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!names.iter().any(|n| n.ends_with(".lock")), "{names:?}");

    let opened = ok(&client, "open_project", json!({"path": "film.tandem.json"})).await;
    assert_eq!(opened["rev"], json!(0));
    ok(&client, "add_track", json!({"track": {"kind": "video"}})).await;
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_save_from_an_older_revision_that_clashes_tells_the_agent_to_ask_the_person() {
    let scratch = Scratch::new("stale-save");
    let client = connect(&scratch.0).await;
    let rev = talk(&client).await;
    // An editor opens the file, then the agent renames the track.
    let opened = std::fs::read_to_string(scratch.path("film.tandem.json")).unwrap();
    let renamed = ok(
        &client,
        "set_track",
        json!({"id": "t_1", "name": "Talk", "base": rev}),
    )
    .await;

    // The person saves a different name from the older copy (#58).
    let mut save: Value = serde_json::from_str(&opened).unwrap();
    save["tracks"][0]["name"] = json!("Interview");
    std::fs::write(
        scratch.path("film.tandem.json"),
        serde_json::to_string_pretty(&save).unwrap(),
    )
    .unwrap();

    let out = call(
        &client,
        "add_marker",
        json!({"marker": {"time": 1}, "base": renamed["rev"]}),
    )
    .await;
    assert_eq!(data(&out)["error"]["code"], "CONFLICT", "{}", text(&out));
    assert_eq!(data(&out)["error"]["op"], "external_edit");
    let said = text(&out);
    assert!(
        said.starts_with("CONFLICT: the person saved the file from an older revision"),
        "{said}"
    );
    assert!(
        said.contains("tracks.t_1.name: their copy had \"Main\", the file now has \"Talk\""),
        "{said}"
    );
    assert!(
        said.contains("tell the person to reload the file"),
        "{said}"
    );
    assert!(said.contains("next to the file as .film."), "{said}");
    assert!(!said.contains("<name>"), "{said}");
}
