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

/// A hand edit of the file that no change has logged yet is named in the summary, as the CLI
/// names it, and reading the summary logs nothing (#18).
#[tokio::test]
async fn the_summary_names_a_hand_edit_not_logged_yet() {
    let scratch = Scratch::new("summary-hand-edit");
    let client = connect(&scratch.0).await;
    let rev = talk(&client).await;
    let clean = text(&call(&client, "summary", json!({})).await);
    assert!(!clean.contains("by hand"), "{clean}");

    let path = scratch.path("film.tandem.json");
    let file = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, file.replace("\"Main\"", "\"Talk\"")).unwrap();
    let log = scratch.path("film.tandem.log.jsonl");
    let logged = std::fs::read_to_string(&log).unwrap();
    let summary = text(&call(&client, "summary", json!({})).await);
    assert_eq!(
        summary.lines().nth(1),
        Some(
            format!("Edited by hand since rev {rev}, not logged yet: the next change logs it.")
                .as_str()
        ),
        "{summary}"
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap(), logged);
    client.cancel().await.unwrap();
}

/// A hand edit of a locked track is refused at the next change with the same error as a tool's
/// edit of it, and the summary says why (#104).
#[tokio::test]
async fn a_hand_edit_of_a_locked_track_is_a_locked_track_error() {
    let scratch = Scratch::new("hand-edit-locked");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    ok(&client, "set_track", json!({"id": "t_1", "locked": true})).await;
    let path = scratch.path("film.tandem.json");
    let file = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, file.replace("\"Main\"", "\"Talk\"")).unwrap();

    let summary = text(&call(&client, "summary", json!({})).await);
    assert!(
        summary.contains("changes locked track t_1 (name)"),
        "{summary}"
    );
    let refused = call(&client, "add_track", json!({"track": {"kind": "audio"}})).await;
    assert_eq!(refused.is_error, Some(true));
    let error = &data(&refused)["error"];
    assert_eq!(error["code"], "TRACK_LOCKED");
    assert_eq!(error["op"], "external_edit");
    assert!(text(&refused).contains("ask them"));
    assert!(std::fs::read_to_string(&path).unwrap().contains("\"Talk\""));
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
    assert!(text(&blind).contains("open_project"), "{}", text(&blind));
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

/// A stale save with no `.last` copy is a conflict that says how to get out, never a cancelled
/// change (#66).
#[tokio::test]
async fn a_stale_save_without_a_last_copy_says_to_take_the_hand_edit_back() {
    let scratch = Scratch::new("stale-no-last");
    let client = connect(&scratch.0).await;
    let rev = talk(&client).await;
    let opened = std::fs::read_to_string(scratch.path("film.tandem.json")).unwrap();
    let renamed = ok(
        &client,
        "set_track",
        json!({"id": "t_1", "name": "Talk", "base": rev}),
    )
    .await;
    std::fs::remove_file(scratch.path(".film.tandem.last")).unwrap();

    let mut save: Value = serde_json::from_str(&opened).unwrap();
    save["settings"]["background"] = json!("#202020");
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
    let said = text(&out);
    assert!(
        said.contains("No copy of the newest version exists"),
        "{said}"
    );
    assert!(said.contains(&format!("revision {rev} again")), "{said}");

    std::fs::write(scratch.path("film.tandem.json"), &opened).unwrap();
    ok(
        &client,
        "add_marker",
        json!({"marker": {"time": 1}, "base": renamed["rev"]}),
    )
    .await;
    let now: Value =
        serde_json::from_str(&std::fs::read_to_string(scratch.path("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(now["tracks"][0]["name"], json!("Talk"));
}

/// The changes an undo or a conflict lists, as (rev, author).
fn listed(changes: &Value) -> Vec<(u64, String)> {
    changes
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["rev"].as_u64().unwrap(),
                c["by"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn undo_and_redo_need_a_read_first() {
    let scratch = Scratch::new("undo-blind");
    let path = scratch.path("film.tandem.json");
    let project = tandemcut_core::Project::new(tandemcut_core::Preset::Square, 30.0);
    tandemcut_core::write_new_file(&path, &project).unwrap();
    person(&scratch, "add_track", json!({"track": {"kind": "video"}}));
    let before = std::fs::read_to_string(&path).unwrap();

    let client = connect(&scratch.0).await;
    for tool in ["undo", "redo"] {
        let blind = call(&client, tool, json!({})).await;
        assert_eq!(data(&blind)["error"]["code"], "READ_FIRST", "{tool}");
        assert!(text(&blind).contains("open_project"), "{}", text(&blind));
    }
    let named = call(&client, "undo", json!({"by": "human"})).await;
    assert_eq!(data(&named)["error"]["code"], "READ_FIRST");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn plain_undo_takes_back_the_agents_own_change_not_the_persons_newer_one() {
    let scratch = Scratch::new("undo-own");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    let mine = ok(&client, "set_clip", json!({"id": "c_1", "volume": 0.5})).await;
    let theirs = person(&scratch, "add_track", json!({"track": {"kind": "audio"}}));
    ok(&client, "summary", json!({})).await;

    let undone = ok(&client, "undo", json!({})).await;
    assert_eq!(
        listed(&undone["changes"]),
        [(
            undone["rev"].as_u64().unwrap(),
            "agent:test-agent".to_owned()
        )],
        "{undone}"
    );
    assert!(
        text(&call(&client, "history", json!({})).await)
            .contains(&format!("undid #{}", mine["rev"]))
    );
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(scratch.path("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(project["tracks"].as_array().unwrap().len(), 2, "{project}");
    assert!(
        project["tracks"][0]["clips"][0].get("volume").is_none(),
        "{project}"
    );
    assert!(theirs < undone["rev"].as_u64().unwrap());
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn an_undo_conflict_lists_only_other_authors_changes() {
    let scratch = Scratch::new("undo-theirs");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    let mine = ok(&client, "set_clip", json!({"id": "c_1", "volume": 0.5})).await;
    ok(&client, "undo", json!({})).await;
    ok(&client, "redo", json!({})).await;
    let theirs = person(&scratch, "set_clip", json!({"id": "c_1", "volume": 0.3}));

    let refused = call(&client, "undo", json!({"rev": mine["rev"]})).await;
    assert_eq!(
        data(&refused)["error"]["code"],
        "CONFLICT",
        "{}",
        text(&refused)
    );
    assert_eq!(
        listed(&data(&refused)["error"]["theirs"]),
        [(theirs, "human:app".to_owned())]
    );
    let said = text(&refused);
    assert!(
        said.contains(&format!("Undo #{theirs} first, or keep both.")),
        "{said}"
    );
    assert_eq!(said.matches("changed by").count(), 1, "{said}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn an_undo_conflict_with_only_the_agents_own_later_change_says_so() {
    let scratch = Scratch::new("undo-mine");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    let first = ok(&client, "set_clip", json!({"id": "c_1", "volume": 0.5})).await;
    ok(&client, "set_clip", json!({"id": "c_1", "volume": 0.4})).await;

    let refused = call(&client, "undo", json!({"rev": first["rev"]})).await;
    assert_eq!(
        data(&refused)["error"]["code"],
        "CONFLICT",
        "{}",
        text(&refused)
    );
    let said = text(&refused);
    assert!(
        said.ends_with(
            &format!(
                "A later change made over this connection (#{}) touched the same things; undo that one first.",
                first["rev"].as_u64().unwrap() + 1
            )
        ),
        "{said}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn numbers_that_are_not_finite_or_far_too_large_are_refused_in_plain_words() {
    let scratch = Scratch::new("numbers");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    let before = std::fs::read_to_string(scratch.path("film.tandem.json")).unwrap();

    let cases = [
        (
            "trim_clip",
            json!({"id": "c_1", "out": 1e308}),
            "out is 1e308, out of range",
        ),
        (
            "trim_clip",
            json!({"id": "c_1", "in": -1e308}),
            "in is -1e308, out of range",
        ),
        (
            "apply_batch",
            json!({"ops": [{"op": "set_clip", "args": {"id": "c_1", "volume": 1e300}}]}),
            "ops[0]: volume is 1e300, out of range",
        ),
        // JSON has no infinity or NaN, so they come as text, which is not a number.
        (
            "trim_clip",
            json!({"id": "c_1", "out": "inf"}),
            "out must be a number, got the text \"inf\"",
        ),
        (
            "set_clip",
            json!({"id": "c_1", "volume": "NaN"}),
            "volume must be a number, got the text \"NaN\"",
        ),
    ];
    for (tool, args, expected) in cases {
        let refused = call(&client, tool, args).await;
        let said = text(&refused);
        assert_eq!(refused.is_error, Some(true), "{tool}: {said}");
        assert_eq!(data(&refused)["error"]["code"], "BAD_INPUT", "{said}");
        assert!(said.contains(expected), "{said}");
        assert!(!said.contains("inf ") && said.len() < 200, "{said}");
    }
    assert_eq!(
        std::fs::read_to_string(scratch.path("film.tandem.json")).unwrap(),
        before
    );

    let huge = call(
        &client,
        "new_project",
        json!({"name": "huge", "fps": 1e300}),
    )
    .await;
    assert_eq!(data(&huge)["error"]["code"], "BAD_INPUT");
    assert_eq!(
        text(&huge),
        "fps is 1e300, out of range: numbers must be between -1e9 and 1e9"
    );
    let fast = call(&client, "new_project", json!({"name": "fast", "fps": 1e8})).await;
    assert!(
        text(&fast).contains("fps must be above 0 and at most 240, got 100000000"),
        "{}",
        text(&fast)
    );
    assert!(!scratch.path("huge.tandem.json").exists());
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn the_agent_can_still_take_back_the_persons_change_when_it_names_it() {
    let scratch = Scratch::new("undo-named");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    let theirs = person(&scratch, "set_clip", json!({"id": "c_1", "volume": 0.3}));
    ok(&client, "summary", json!({})).await;

    // Kept as the CLI has it, by the maintainer's choice in #63.
    let undone = ok(&client, "undo", json!({"by": "human"})).await;
    assert!(text(&call(&client, "history", json!({})).await).contains(&format!("undid #{theirs}")));
    assert_eq!(listed(&undone["changes"]).len(), 1, "{undone}");
    client.cancel().await.unwrap();
}

/// Fields the format does not know are kept as they are, large numbers included: only the
/// operations' own number fields are range-checked (project format, rule 4). A known field
/// inside `animation`, whose `in` and `out` are names, is not mistaken for a time.
#[tokio::test]
async fn unknown_fields_keep_any_number() {
    let scratch = Scratch::new("unknown-numbers");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    ok(
        &client,
        "add_asset",
        json!({"asset": {"id": "a_big", "kind": "video", "path": "m.mp4", "bytes": 5_000_000_000_u64,
                         "meta": {"start": 1.7e12}}}),
    )
    .await;
    ok(
        &client,
        "set_clip",
        json!({"id": "c_1", "transform": {"scale": 1.5, "recorded_at_ms": 1_765_550_000_000_u64, "lens": {"x": 3e10}}}),
    )
    .await;
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(scratch.path("film.tandem.json")).unwrap())
            .unwrap();
    let asset = &project["assets"][1];
    assert_eq!(asset["bytes"], json!(5_000_000_000_u64), "{asset}");
    assert_eq!(
        asset["meta"],
        json!({"start": 1_700_000_000_000_u64}),
        "{asset}"
    );
    let clip = &project["tracks"][0]["clips"][0];
    assert_eq!(
        clip["transform"],
        json!({"scale": 1.5, "recorded_at_ms": 1_765_550_000_000_u64, "lens": {"x": 30_000_000_000_u64}}),
        "{clip}"
    );

    // A known field inside a known object is still checked.
    let refused = call(
        &client,
        "set_clip",
        json!({"id": "c_1", "transform": {"scale": -2e9}}),
    )
    .await;
    assert_eq!(
        text(&refused),
        "transform.scale is -2e9, out of range: numbers must be between -1e9 and 1e9"
    );
    client.cancel().await.unwrap();
}
