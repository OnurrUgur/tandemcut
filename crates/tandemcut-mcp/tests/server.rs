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
    connect_with(dir, Vec::new()).await
}

/// [`connect`], with the server allowed the media in `allow_media` too.
async fn connect_with(dir: &Path, allow_media: Vec<PathBuf>) -> Client {
    connect_to(Options {
        dir: dir.to_owned(),
        project: None,
        actor: None,
        program: None,
        allow_media,
    })
    .await
}

/// A client named `test-agent` connected to a server made with `options`.
async fn connect_to(options: Options) -> Client {
    let (server_io, client_io) = tokio::io::duplex(1 << 16);
    let server = Server::new(options);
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
        "preview_frame",
        "contact_sheet",
        "add_media",
        "transcribe",
        "transcribe_status",
        "style_captions",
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
    assert!(
        !names
            .iter()
            .any(|n| n.ends_with(".lock") || n.ends_with(".turn")),
        "{names:?}"
    );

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
        assert!(text(&blind).contains("history"), "{}", text(&blind));
    }
    let named = call(&client, "undo", json!({"by": "human"})).await;
    assert_eq!(data(&named)["error"]["code"], "READ_FIRST");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    client.cancel().await.unwrap();
}

/// After a restart the connection is new: `history` shows the old session's ID in its text and
/// is read enough for `undo {"session": …}`, though not for an edit (#142).
#[tokio::test]
async fn after_a_restart_history_is_enough_to_undo_an_old_session() {
    let scratch = Scratch::new("undo-after-restart");
    let first = connect(&scratch.0).await;
    talk_without_media(&first).await;
    ok(&first, "add_track", json!({"track": {"kind": "video"}})).await;
    let old = ok(&first, "history", json!({})).await["session"]
        .as_str()
        .unwrap()
        .to_owned();
    first.cancel().await.unwrap();
    let path = scratch.path("film.tandem.json");
    let before: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(!before["tracks"].as_array().unwrap().is_empty(), "{before}");

    let client = connect(&scratch.0).await;
    let listed = call(&client, "history", json!({})).await;
    let listing = text(&listed);
    let header = format!("\nSession {old}:\n  #");
    assert!(listing.contains(&header), "{listing}");
    // History is not a read of the project: an edit still asks for one.
    let blind = call(&client, "add_track", json!({"track": {"kind": "audio"}})).await;
    assert_eq!(
        data(&blind)["error"]["code"],
        "READ_FIRST",
        "{}",
        text(&blind)
    );

    let undone = ok(&client, "undo", json!({"session": old})).await;
    assert!(undone["rev"].as_u64().is_some(), "{undone}");
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(after["tracks"], json!([]), "{after}");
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

/// `film.tandem.json` in `dir`: 640 × 360 at 30 fps, two seconds of captions in the DejaVu font
/// the libass bindings test with, so the pictures need no media made by the `ffmpeg` command.
fn captions_project(dir: &Path) {
    std::fs::create_dir_all(dir.join("fonts")).unwrap();
    let font =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tandemcut-ass/tests/fonts/DejaVuSans.ttf");
    std::fs::copy(font, dir.join("fonts/DejaVuSans.ttf")).unwrap();
    let project = json!({
        "tandemcut": "0.1",
        "rev": 0,
        "head": "0000000000000000",
        "settings": {"width": 640, "height": 360, "fps": 30.0, "background": "#203040"},
        "assets": [{"id": "a_font", "kind": "font", "path": "fonts/DejaVuSans.ttf"}],
        "tracks": [{"id": "t_s", "kind": "subtitle",
                    "style": {"font": "a_font", "size": 48, "color": "#FFFFFF"},
                    "captions": [
                        {"id": "s_1", "start": 0.0, "end": 1.0, "text": "Bir"},
                        {"id": "s_2", "start": 1.0, "end": 2.0, "text": "İki"}
                    ]}]
    });
    std::fs::write(
        dir.join("film.tandem.json"),
        serde_json::to_string_pretty(&project).unwrap(),
    )
    .unwrap();
}

/// The one image of a result: its MIME type and base64 data.
fn image(result: &CallToolResult) -> (String, String) {
    let images: Vec<_> = result
        .content
        .iter()
        .filter_map(|c| c.as_image())
        .map(|i| (i.mime_type.clone(), i.data.clone()))
        .collect();
    assert_eq!(images.len(), 1, "{}", text(result));
    images.into_iter().next().unwrap()
}

/// Width and height from the start-of-frame marker of a base64 JPEG.
fn jpeg_size(data: &str) -> (u32, u32) {
    let bytes = decode_base64(data);
    assert_eq!(&bytes[..2], &[0xFF, 0xD8], "not a JPEG");
    let mut i = 2;
    while i + 9 < bytes.len() {
        assert_eq!(bytes[i], 0xFF);
        let marker = bytes[i + 1];
        let length = usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]));
        if (0xC0..=0xC3).contains(&marker) {
            let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]);
            let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]);
            return (u32::from(w), u32::from(h));
        }
        i += 2 + length;
    }
    panic!("no start-of-frame marker");
}

fn decode_base64(data: &str) -> Vec<u8> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits = 0u32;
    let mut count = 0;
    let mut out = Vec::new();
    for c in data.bytes().filter(|&c| c != b'=') {
        let value = ALPHABET.iter().position(|&a| a == c).expect("base64") as u32;
        bits = bits << 6 | value;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    out
}

#[tokio::test]
async fn shows_a_frame_and_a_contact_sheet_as_images() {
    let scratch = Scratch::new("pictures");
    captions_project(&scratch.0);
    let before = std::fs::read(scratch.path("film.tandem.json")).unwrap();
    let client = connect(&scratch.0).await;

    let frame = call(&client, "preview_frame", json!({"time": 1.5, "width": 320})).await;
    assert_ne!(frame.is_error, Some(true), "{}", text(&frame));
    let (mime, jpeg) = image(&frame);
    assert_eq!(mime, "image/jpeg");
    assert_eq!(jpeg_size(&jpeg), (320, 180));
    assert_eq!(text(&frame), "Frame 45 at 0:01.500 (rev 0), 320x180.");
    let facts = data(&frame);
    assert_eq!(facts["frame"], 45);
    assert_eq!(facts["rev"], 0);

    // Without a width: the widest the server returns.
    let frame = call(&client, "preview_frame", json!({"time": 0})).await;
    assert_eq!(jpeg_size(&image(&frame).1), (960, 540));

    let sheet = call(&client, "contact_sheet", json!({"n": 4, "width": 640})).await;
    assert_ne!(sheet.is_error, Some(true), "{}", text(&sheet));
    let (_, jpeg) = image(&sheet);
    let facts = data(&sheet);
    assert_eq!(
        jpeg_size(&jpeg),
        (
            facts["width"].as_u64().unwrap() as u32,
            facts["height"].as_u64().unwrap() as u32
        )
    );
    assert_eq!(facts["width"], 640);
    assert_eq!(facts["times"].as_array().unwrap().len(), 4);
    assert!(
        text(&sheet).starts_with("4 frames of rev 0,"),
        "{}",
        text(&sheet)
    );

    // Looking changes nothing: no log, the same file.
    assert!(!tandemcut_core::log::log_path(&scratch.path("film.tandem.json")).exists());
    assert_eq!(
        std::fs::read(scratch.path("film.tandem.json")).unwrap(),
        before
    );
}

#[tokio::test]
async fn refuses_a_picture_it_cannot_make_with_the_reason() {
    let scratch = Scratch::new("pictures-bad");
    captions_project(&scratch.0);
    let client = connect(&scratch.0).await;
    for (tool, args, code, words) in [
        (
            "preview_frame",
            json!({"time": 9}),
            "PICTURE_FAILED",
            "past the end",
        ),
        ("preview_frame", json!({}), "BAD_INPUT", "time is required"),
        (
            "preview_frame",
            json!({"time": -1}),
            "BAD_INPUT",
            "0 or later",
        ),
        (
            "preview_frame",
            json!({"time": 1, "width": 2000}),
            "BAD_INPUT",
            "16 to 960",
        ),
        ("contact_sheet", json!({"n": 0}), "BAD_INPUT", "1 to 100"),
        (
            "contact_sheet",
            json!({"n": 100, "width": 16}),
            "PICTURE_FAILED",
            "too narrow",
        ),
    ] {
        let result = call(&client, tool, args.clone()).await;
        assert_eq!(result.is_error, Some(true), "{tool} {args}");
        assert_eq!(
            data(&result)["error"]["code"],
            code,
            "{tool} {args}: {}",
            text(&result)
        );
        assert!(
            text(&result).contains(words),
            "{tool} {args}: {}",
            text(&result)
        );
        assert!(result.content.iter().all(|c| c.as_image().is_none()));
    }
}

#[tokio::test]
async fn a_picture_of_a_logged_project_with_a_hand_edit_says_so_and_logs_nothing() {
    let scratch = Scratch::new("pictures-logged");
    captions_project(&scratch.0);
    let file = scratch.path("film.tandem.json");
    let client = connect(&scratch.0).await;
    ok(&client, "summary", json!({})).await;
    ok(&client, "set_caption", json!({"id": "s_1", "text": "Bir!"})).await;
    // The person edits the file by hand; nothing has logged it yet.
    let mut project: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let rev = project["rev"].as_u64().unwrap();
    project["tracks"][0]["captions"][1]["text"] = json!("Üç");
    std::fs::write(&file, serde_json::to_string_pretty(&project).unwrap()).unwrap();
    let log = tandemcut_core::log::log_path(&file);
    let last = tandemcut_core::log::last_path(&file);
    let before: Vec<Vec<u8>> = [&file, &log, &last]
        .iter()
        .map(|p| std::fs::read(p).unwrap())
        .collect();

    let frame = call(&client, "preview_frame", json!({"time": 1.5, "width": 320})).await;
    assert_eq!(
        text(&frame),
        format!("Frame 45 at 0:01.500 (rev {rev} and a hand edit not logged yet), 320x180.")
    );
    let sheet = call(&client, "contact_sheet", json!({"n": 1, "width": 320})).await;
    assert!(
        text(&sheet).starts_with(&format!(
            "1 frame of rev {rev} and a hand edit not logged yet,"
        )),
        "{}",
        text(&sheet)
    );

    let after: Vec<Vec<u8>> = [&file, &log, &last]
        .iter()
        .map(|p| std::fs::read(p).unwrap())
        .collect();
    assert_eq!(
        before, after,
        "looking changed the file, the log or the last state"
    );
}

/// `media/clip.mp4` (one second of video with sound), `media/still.png` and `media/tone.wav`
/// (two seconds of sound) in `dir`, made with the `ffmpeg` command; `false` when it is not
/// installed.
fn media(dir: &Path) -> bool {
    let ffmpeg = |args: &[&str]| {
        std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y"])
            .args(args)
            .current_dir(dir)
            .output()
    };
    if ffmpeg(&["-version"]).is_err() {
        eprintln!("skipped: the ffmpeg command is not installed (macOS: brew install ffmpeg)");
        return false;
    }
    std::fs::create_dir_all(dir.join("media")).unwrap();
    for args in [
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x180:rate=30:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=1",
            "-shortest",
            "-pix_fmt",
            "yuv420p",
            "media/clip.mp4",
        ][..],
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=64x64",
            "-frames:v",
            "1",
            "media/still.png",
        ][..],
        &["-f", "lavfi", "-i", "sine=duration=2", "media/tone.wav"][..],
    ] {
        let out = ffmpeg(args).unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    true
}

#[tokio::test]
async fn adds_media_as_assets_and_clips_in_one_change() {
    let scratch = Scratch::new("add-media");
    if !media(&scratch.0) {
        return;
    }
    std::fs::write(scratch.path("media/notes.txt"), "not media").unwrap();
    let client = connect(&scratch.0).await;
    ok(
        &client,
        "new_project",
        json!({"name": "film", "preset": "horizontal"}),
    )
    .await;
    ok(
        &client,
        "add_track",
        json!({"track": {"kind": "video", "name": "Main"}}),
    )
    .await;

    let added = call(
        &client,
        "add_media",
        json!({"files": ["media/clip.mp4", "media/still.png"], "track": "t_1"}),
    )
    .await;
    assert_ne!(added.is_error, Some(true), "{}", text(&added));
    assert!(
        text(&added).contains("Created a_clip, c_1, a_still, c_2."),
        "{}",
        text(&added)
    );
    assert_eq!(data(&added)["assets"], json!(["a_clip", "a_still"]));

    let project: Value =
        serde_json::from_str(&text(&call(&client, "get_project", json!({})).await)).unwrap();
    assert_eq!(project["assets"][0]["path"], "media/clip.mp4");
    assert_eq!(project["assets"][0]["kind"], "video");
    assert_eq!(project["assets"][1]["kind"], "image");
    let clips = &project["tracks"][0]["clips"];
    assert_eq!(clips[0]["start"], 0.0);
    let length = clips[0]["out"].as_f64().unwrap();
    assert!((length - 1.0).abs() < 0.1, "{length}");
    assert_eq!(clips[1]["start"], clips[0]["out"]);
    assert_eq!(clips[1]["duration"], 5.0);

    // The reply says where each clip went and how long it is, as `summary` writes it, so the
    // agent can plan a cut without reading the project again (#151).
    let at = |s: f64| tandemcut_core::time::format_time(s);
    assert_eq!(
        text(&added).lines().skip(1).take(2).collect::<Vec<_>>(),
        [
            format!("c_1 0:00.000–{} a_clip ({} long)", at(length), at(length)),
            format!(
                "c_2 {}–{} a_still (an image, 5 s)",
                at(length),
                at(length + 5.0)
            ),
        ],
        "{}",
        text(&added)
    );
    assert_eq!(
        data(&added)["added"],
        json!([
            {"asset": "a_clip", "kind": "video", "length": length, "clip": "c_1",
             "start": 0.0, "end": length},
            {"asset": "a_still", "kind": "image", "length": 5.0, "clip": "c_2",
             "start": length, "end": length + 5.0},
        ])
    );

    // One undo step takes all of it back.
    ok(&client, "undo", json!({})).await;
    let project: Value =
        serde_json::from_str(&text(&call(&client, "get_project", json!({})).await)).unwrap();
    assert_eq!(project["assets"], json!([]));

    // Without a track, each asset still says how long it is.
    let alone = call(
        &client,
        "add_media",
        json!({"files": ["media/clip.mp4", "media/still.png"]}),
    )
    .await;
    assert_ne!(alone.is_error, Some(true), "{}", text(&alone));
    let ids = data(&alone)["assets"].clone();
    let (clip, still) = (ids[0].as_str().unwrap(), ids[1].as_str().unwrap());
    assert_eq!(
        text(&alone).lines().skip(1).take(2).collect::<Vec<_>>(),
        [
            format!("{clip} {} long", at(length)),
            format!("{still} is an image: 5 s as a clip"),
        ],
        "{}",
        text(&alone)
    );
    assert_eq!(
        data(&alone)["added"],
        json!([
            {"asset": clip, "kind": "video", "length": length},
            {"asset": still, "kind": "image", "length": 5.0},
        ])
    );
    ok(&client, "undo", json!({})).await;

    // Onto a track that has a clip, the new one follows it; on an audio track, audio says how
    // long it is; a font has no length.
    ok(
        &client,
        "add_media",
        json!({"files": ["media/clip.mp4"], "track": "t_1"}),
    )
    .await;
    let after = ok(
        &client,
        "add_media",
        json!({"files": ["media/clip.mp4"], "track": "t_1"}),
    )
    .await;
    let entry = &after["added"][0];
    assert_eq!(
        (entry["start"].as_f64(), entry["end"].as_f64()),
        (Some(length), Some(2.0 * length))
    );
    ok(&client, "add_track", json!({"track": {"kind": "audio"}})).await;
    let sound = call(
        &client,
        "add_media",
        json!({"files": ["media/tone.wav"], "track": "t_2"}),
    )
    .await;
    let entry = &data(&sound)["added"][0];
    let tone = entry["length"].as_f64().unwrap();
    assert!((tone - 2.0).abs() < 0.01, "{tone}");
    assert_eq!(entry["kind"], "audio");
    assert_eq!(
        text(&sound).lines().nth(1),
        Some(
            format!(
                "{} 0:00.000–{} {} ({} long)",
                entry["clip"].as_str().unwrap(),
                at(tone),
                entry["asset"].as_str().unwrap(),
                at(tone)
            )
            .as_str()
        ),
        "{}",
        text(&sound)
    );
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tandemcut-ass/tests/fonts/DejaVuSans.ttf"),
        scratch.path("media/DejaVuSans.ttf"),
    )
    .unwrap();
    let font = call(
        &client,
        "add_media",
        json!({"files": ["media/DejaVuSans.ttf"]}),
    )
    .await;
    assert_ne!(font.is_error, Some(true), "{}", text(&font));
    let entry = &data(&font)["added"][0];
    assert_eq!(entry["length"], Value::Null, "{entry}");
    assert_eq!(
        text(&font).lines().nth(1),
        Some(
            format!(
                "{} has no length (a font)",
                entry["asset"].as_str().unwrap()
            )
            .as_str()
        ),
        "{}",
        text(&font)
    );
    for _ in 0..5 {
        ok(&client, "undo", json!({})).await;
    }

    for (args, code, words) in [
        (
            json!({"files": ["media/none.mp4"]}),
            "NOT_FOUND",
            "does not exist",
        ),
        (json!({"files": ["media"]}), "BAD_INPUT", "is not a file"),
        // Outside the folder, a file that exists and one that does not get the same answer.
        (
            json!({"files": [concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")]}),
            "BAD_INPUT",
            "is not inside the folder",
        ),
        (
            json!({"files": [concat!(env!("CARGO_MANIFEST_DIR"), "/none.mp4")]}),
            "BAD_INPUT",
            "is not inside the folder",
        ),
        (
            json!({"files": ["../clip.mp4"]}),
            "BAD_INPUT",
            "is not inside the folder",
        ),
        (
            json!({"files": ["media/gone/../../../clip.mp4"]}),
            "BAD_INPUT",
            "is not inside the folder",
        ),
        (
            json!({"files": ["media/notes.txt"]}),
            "UNREADABLE_MEDIA",
            "cannot read",
        ),
        (
            json!({"files": ["media/clip.mp4"], "track": "t_9"}),
            "BAD_INPUT",
            "no track with ID t_9",
        ),
        (
            json!({"files": ["media/clip.mp4"], "at": 2}),
            "BAD_INPUT",
            "give a track too",
        ),
        (json!({"files": []}), "BAD_INPUT", "one or more"),
    ] {
        let result = call(&client, "add_media", args.clone()).await;
        assert_eq!(result.is_error, Some(true), "{args}");
        assert_eq!(
            data(&result)["error"]["code"],
            code,
            "{args}: {}",
            text(&result)
        );
        assert!(text(&result).contains(words), "{args}: {}", text(&result));
    }
}

#[tokio::test]
async fn transcribe_checks_its_arguments_and_needs_the_tandemcut_program() {
    let scratch = Scratch::new("transcribe-args");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    for (args, code, words) in [
        (json!({}), "BAD_INPUT", "give clip"),
        (
            json!({"clip": "c_1", "track": "t_1"}),
            "BAD_INPUT",
            "give clip",
        ),
        // A server made without the program (this test's) cannot start one.
        (json!({"clip": "c_1"}), "UNAVAILABLE", "tandemcut mcp"),
    ] {
        let result = call(&client, "transcribe", args.clone()).await;
        assert_eq!(result.is_error, Some(true), "{args}");
        assert_eq!(data(&result)["error"]["code"], code, "{args}");
        assert!(text(&result).contains(words), "{args}: {}", text(&result));
    }
    let result = call(&client, "transcribe_status", json!({})).await;
    assert_eq!(data(&result)["error"]["code"], "NOT_FOUND");
    assert!(
        text(&result).contains("no transcribe jobs"),
        "{}",
        text(&result)
    );
    let result = call(&client, "transcribe_status", json!({"job": "../x"})).await;
    assert_eq!(data(&result)["error"]["code"], "NOT_FOUND");
}

#[tokio::test]
async fn transcribe_status_shows_a_job_running_done_or_failed() {
    use tandemcut_core::transcribe_job::{TranscribeJob, TranscribeJobs};

    let scratch = Scratch::new("transcribe-status");
    let client = connect(&scratch.0).await;
    talk(&client).await;
    let project = scratch.path("film.tandem.json");
    let jobs = TranscribeJobs::of(&project);

    // Running: this test holds the job's lock, as its process would.
    let hold = jobs.hold("x1").unwrap();
    let mut running = TranscribeJob::started("x1", &project);
    running.step = "downloading the small model (190 MB)".into();
    running.percent = Some(40.0);
    jobs.write(&running).unwrap();
    let status = ok(&client, "transcribe_status", json!({"job": "x1"})).await;
    assert_eq!(status["state"], "running");
    assert_eq!(status["percent"], 40.0);
    let result = call(&client, "transcribe_status", json!({})).await;
    assert!(
        text(&result).contains("downloading the small model (190 MB), 40%"),
        "{}",
        text(&result)
    );

    let mut done = running.clone();
    done.end(
        json!({"ok": true, "rev": 9, "changed": true, "created_ids": ["t_subs"],
        "warnings": [], "summary": "Transcribed c_1: 12 words into captions on t_subs"}),
    );
    jobs.write(&done).unwrap();
    drop(hold);
    let result = call(&client, "transcribe_status", json!({"job": "x1"})).await;
    assert_ne!(result.is_error, Some(true), "{}", text(&result));
    assert!(
        text(&result).contains("Transcribed c_1: 12 words into captions on t_subs (rev 9)"),
        "{}",
        text(&result)
    );
    assert_eq!(data(&result)["created_ids"], json!(["t_subs"]));
    assert_eq!(data(&result)["created_count"], 1);

    // Hundreds of new captions: the count, and only the first few IDs.
    let mut many = TranscribeJob::started("x0", &project);
    let ids: Vec<String> = std::iter::once("t_subs".to_owned())
        .chain((1..=390).map(|n| format!("s_{n}")))
        .collect();
    many.end(
        json!({"ok": true, "rev": 10, "changed": true, "created_ids": ids,
        "warnings": [], "summary": "Transcribed c_1"}),
    );
    jobs.write(&many).unwrap();
    let result = call(&client, "transcribe_status", json!({"job": "x0"})).await;
    assert_eq!(data(&result)["created_count"], 391);
    assert_eq!(data(&result)["created_ids"].as_array().unwrap().len(), 10);
    assert_eq!(data(&result)["created_ids"][0], "t_subs");
    assert!(
        text(&result).contains("It created 391 items"),
        "{}",
        text(&result)
    );

    let mut failed = TranscribeJob::started("x2", &project);
    failed.end(json!({"ok": false, "error": {"code": "MODEL_CHANGED", "message": "the downloaded file changed"}}));
    jobs.write(&failed).unwrap();
    let result = call(&client, "transcribe_status", json!({})).await;
    assert_eq!(result.is_error, Some(true));
    assert_eq!(data(&result)["error"]["code"], "MODEL_CHANGED");
    assert_eq!(data(&result)["error"]["job"], "x2");
    assert!(
        text(&result).contains("nothing was changed"),
        "{}",
        text(&result)
    );

    // A record whose process is gone, with no lock held, was killed.
    jobs.write(&TranscribeJob::started("x3", &project)).unwrap();
    let result = call(&client, "transcribe_status", json!({"job": "x3"})).await;
    assert_eq!(data(&result)["error"]["code"], "KILLED");
    assert_eq!(
        text(&result).matches("nothing was changed").count(),
        1,
        "{}",
        text(&result)
    );
}

/// Asserts that `result` is a `BAD_INPUT` error saying `named` is outside the folder, with no
/// picture in it.
fn fenced_out(result: &CallToolResult, named: &str) {
    assert_eq!(result.is_error, Some(true), "{}", text(result));
    assert_eq!(
        data(result)["error"]["code"],
        "BAD_INPUT",
        "{}",
        text(result)
    );
    let message = text(result);
    assert!(message.contains(named), "{message}");
    assert!(
        message.contains("is not inside the folder the server runs in"),
        "{message}"
    );
    assert!(message.contains("--allow-media"), "{message}");
    assert!(
        result.content.iter().all(|c| c.as_image().is_none()),
        "{message}"
    );
}

#[tokio::test]
async fn add_asset_and_apply_batch_refuse_media_outside_the_folder() {
    let scratch = Scratch::new("fence-add");
    std::fs::create_dir_all(scratch.path("in")).unwrap();
    let client = connect(&scratch.path("in")).await;
    talk(&client).await;
    let path = scratch.path("in/film.tandem.json");
    let before = std::fs::read_to_string(&path).unwrap();
    std::fs::write(scratch.path("outside.mp4"), "").unwrap();

    // A file that exists and one that does not get the same answer.
    for given in [
        "../outside.mp4".to_owned(),
        "../none.mp4".to_owned(),
        "media/../../outside.mp4".to_owned(),
        scratch.path("outside.mp4").to_str().unwrap().to_owned(),
        concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml").to_owned(),
    ] {
        let result = call(
            &client,
            "add_asset",
            json!({"asset": {"id": "a_x", "kind": "video", "path": given}}),
        )
        .await;
        fenced_out(&result, "asset a_x");
        let result = call(
            &client,
            "apply_batch",
            json!({"ops": [
                {"op": "add_track", "args": {"track": {"kind": "video", "name": "B"}}},
                {"op": "add_asset", "args": {"asset": {"id": "a_y", "kind": "video", "path": given}}}
            ]}),
        )
        .await;
        fenced_out(&result, "asset a_y");
    }
    // Nothing was written.
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

    // Inside the folder an asset needs no file yet.
    ok(
        &client,
        "add_asset",
        json!({"asset": {"id": "a_later", "kind": "image", "path": "media/later.png"}}),
    )
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_inside_the_folder_that_points_outside_is_outside() {
    let scratch = Scratch::new("fence-link");
    std::fs::create_dir_all(scratch.path("in")).unwrap();
    std::fs::create_dir_all(scratch.path("elsewhere")).unwrap();
    std::fs::write(scratch.path("elsewhere/still.png"), "").unwrap();
    std::os::unix::fs::symlink(scratch.path("elsewhere"), scratch.path("in/media")).unwrap();
    let client = connect(&scratch.path("in")).await;
    talk_without_media(&client).await;

    let result = call(
        &client,
        "add_asset",
        json!({"asset": {"id": "a_still", "kind": "image", "path": "media/still.png"}}),
    )
    .await;
    fenced_out(&result, "asset a_still");
    let result = call(&client, "add_media", json!({"files": ["media/still.png"]})).await;
    fenced_out(&result, "media/still.png");
    // A part that does not exist, then `..`, does not hide the link behind it.
    std::fs::create_dir_all(scratch.path("in/real")).unwrap();
    std::fs::write(scratch.path("in/real/in.png"), "").unwrap();
    for given in [
        "nodir/../media/still.png",
        "real/in.png/../../media/still.png",
    ] {
        let result = call(
            &client,
            "add_asset",
            json!({"asset": {"id": "a_still", "kind": "image", "path": given}}),
        )
        .await;
        fenced_out(&result, "asset a_still");
    }
}

/// A new project in the server's folder with no assets.
async fn talk_without_media(client: &Client) {
    ok(
        client,
        "new_project",
        json!({"name": "film", "preset": "horizontal"}),
    )
    .await;
}

#[tokio::test]
async fn the_pictures_and_transcribe_refuse_a_hand_edited_asset_outside_the_folder() {
    let scratch = Scratch::new("fence-hand");
    std::fs::create_dir_all(scratch.path("in")).unwrap();
    captions_project(&scratch.path("in"));
    // The person points an asset outside the folder by hand.
    let path = scratch.path("in/film.tandem.json");
    let mut project: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    std::fs::create_dir_all(scratch.path("fonts")).unwrap();
    std::fs::copy(
        scratch.path("in/fonts/DejaVuSans.ttf"),
        scratch.path("fonts/DejaVuSans.ttf"),
    )
    .unwrap();
    project["assets"][0]["path"] = json!("../fonts/DejaVuSans.ttf");
    std::fs::write(&path, serde_json::to_string_pretty(&project).unwrap()).unwrap();
    let client = connect(&scratch.path("in")).await;

    for (tool, args) in [
        ("preview_frame", json!({"time": 0.5})),
        ("contact_sheet", json!({"n": 2})),
        ("transcribe", json!({"track": "t_s"})),
    ] {
        let result = call(&client, tool, args).await;
        fenced_out(&result, "asset a_font");
    }
}

#[tokio::test]
async fn a_folder_given_with_allow_media_is_inside() {
    let scratch = Scratch::new("fence-allow");
    std::fs::create_dir_all(scratch.path("in")).unwrap();
    captions_project(&scratch.path("music"));
    std::fs::remove_file(scratch.path("music/film.tandem.json")).unwrap();
    captions_project(&scratch.path("in"));
    let path = scratch.path("in/film.tandem.json");
    let mut project: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    project["assets"][0]["path"] = json!("../music/fonts/DejaVuSans.ttf");
    std::fs::write(&path, serde_json::to_string_pretty(&project).unwrap()).unwrap();

    let client = connect_with(&scratch.path("in"), vec![scratch.path("music")]).await;
    let frame = call(&client, "preview_frame", json!({"time": 0.5, "width": 320})).await;
    assert_ne!(frame.is_error, Some(true), "{}", text(&frame));
    image(&frame);
    ok(&client, "get_project", json!({})).await;
    ok(
        &client,
        "add_asset",
        json!({"asset": {"id": "a_song", "kind": "audio", "path": "../music/song.mp3"}}),
    )
    .await;
    // Another folder next to it is still outside.
    let result = call(
        &client,
        "add_asset",
        json!({"asset": {"id": "a_other", "kind": "audio", "path": "../other/song.mp3"}}),
    )
    .await;
    fenced_out(&result, "asset a_other");
}

#[tokio::test]
async fn a_project_named_outside_the_folder_lets_no_media_in() {
    let scratch = Scratch::new("fence-project");
    std::fs::create_dir_all(scratch.path("in")).unwrap();
    std::fs::create_dir_all(scratch.path("away")).unwrap();
    std::fs::write(scratch.path("away/b.png"), "").unwrap();
    std::fs::create_dir_all(scratch.path("film")).unwrap();
    std::fs::write(scratch.path("film/b.png"), "").unwrap();
    // The person names a project file that does not exist, in a folder outside the server's.
    let client = connect_to(Options {
        dir: scratch.path("in"),
        project: Some(scratch.path("film/missing.tandem.json")),
        actor: None,
        program: None,
        allow_media: Vec::new(),
    })
    .await;
    talk_without_media(&client).await;
    for given in [
        scratch.path("away/b.png").to_str().unwrap().to_owned(),
        scratch.path("film/b.png").to_str().unwrap().to_owned(),
        "../away/b.png".to_owned(),
    ] {
        let result = call(
            &client,
            "add_asset",
            json!({"asset": {"id": "a_b", "kind": "image", "path": given}}),
        )
        .await;
        fenced_out(&result, "asset a_b");
    }
}

/// A job record as `tandemcut render` writes it, in the jobs folder of `film.tandem.json`.
fn job_record(dir: &Path, id: &str, state: &str, error: Option<&str>) {
    let jobs = dir.join(".film.tandem.jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let job = json!({
        "id": id, "state": state, "percent": if state == "done" { 100.0 } else { 40.0 },
        "frame": if state == "done" { 60 } else { 24 }, "frames": 60, "fps": 120.0,
        "eta_s": null, "peak_rss_mb": 210.5,
        "output": dir.join("film.mp4"), "width": 640, "height": 360,
        "project": dir.join("film.tandem.json"), "rev": 0, "pid": 1,
        "started_at": "2026-12-15T05:00:00Z", "ended_at": "2026-12-15T05:00:02Z",
        "error": error
    });
    std::fs::write(jobs.join(format!("{id}.json")), job.to_string()).unwrap();
}

#[tokio::test]
async fn render_tools_are_listed_and_need_the_program() {
    let scratch = Scratch::new("render-program");
    captions_project(&scratch.0);
    let client = connect(&scratch.0).await;
    let tools = client.list_all_tools().await.unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for tool in ["render", "render_start", "render_status", "render_cancel"] {
        assert!(names.contains(&tool), "{tool} is missing");
    }
    let status = tools.iter().find(|t| t.name == "render_status").unwrap();
    assert_eq!(
        status.annotations.as_ref().and_then(|a| a.read_only_hint),
        Some(true)
    );

    // A server made without `tandemcut mcp` has no program to run.
    for tool in ["render", "render_start"] {
        let result = call(&client, tool, json!({})).await;
        assert_eq!(result.is_error, Some(true), "{tool}");
        assert_eq!(data(&result)["error"]["code"], "UNAVAILABLE", "{tool}");
    }
    // The input is checked first.
    for (args, says) in [
        (json!({"preset": "4k"}), "preset must be 1080p or 720p"),
        (json!({"output": "film.webm"}), "must be an .mp4 file"),
        (json!({"output": "../film.mp4"}), "not inside the folder"),
    ] {
        let result = call(&client, "render_start", args.clone()).await;
        assert_eq!(data(&result)["error"]["code"], "BAD_INPUT", "{args}");
        assert!(text(&result).contains(says), "{args}: {}", text(&result));
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_render_writes_only_in_the_servers_own_folder() {
    let scratch = Scratch::new("render-output");
    std::fs::create_dir_all(scratch.path("in/out")).unwrap();
    captions_project(&scratch.path("in"));
    std::fs::create_dir_all(scratch.path("music")).unwrap();
    let client = connect_with(&scratch.path("in"), vec![scratch.path("music")]).await;
    let music = scratch.path("music/film.mp4");
    for (output, says) in [
        // An --allow-media folder is for reading media, not for writing.
        (music.to_str().unwrap(), "not inside the folder"),
        ("../music/film.mp4", "not inside the folder"),
        ("out.mp4/", "must be an .mp4 file"),
        ("missing/film.mp4", "does not exist"),
    ] {
        let result = call(&client, "render_start", json!({"output": output})).await;
        assert_eq!(data(&result)["error"]["code"], "BAD_INPUT", "{output}");
        assert!(text(&result).contains(says), "{output}: {}", text(&result));
    }
    // A folder is no file to write, whatever it is called.
    std::fs::create_dir_all(scratch.path("in/folder.mp4")).unwrap();
    let result = call(&client, "render_start", json!({"output": "folder.mp4"})).await;
    assert_eq!(data(&result)["error"]["code"], "BAD_INPUT");
    assert!(text(&result).contains("is a folder"), "{}", text(&result));
    // Checked before anything runs: this server has no program to render with.
    let fine = call(&client, "render_start", json!({"output": "out/film.mp4"})).await;
    assert_eq!(
        data(&fine)["error"]["code"],
        "UNAVAILABLE",
        "{}",
        text(&fine)
    );
    client.cancel().await.unwrap();

    // Without `output` the render writes next to the project, which is checked the same way.
    std::fs::create_dir_all(scratch.path("away")).unwrap();
    std::fs::write(
        scratch.path("away/film.tandem.json"),
        json!({"tandemcut": "0.1", "rev": 0, "head": "0000000000000000",
               "settings": {"width": 640, "height": 360, "fps": 30.0},
               "assets": [], "tracks": []})
        .to_string(),
    )
    .unwrap();
    let client = connect_to(Options {
        dir: scratch.path("in"),
        project: Some(scratch.path("away/film.tandem.json")),
        actor: None,
        program: None,
        allow_media: Vec::new(),
    })
    .await;
    let result = call(&client, "render_start", json!({})).await;
    assert_eq!(
        data(&result)["error"]["code"],
        "BAD_INPUT",
        "{}",
        text(&result)
    );
    assert!(
        text(&result).contains("not inside the folder"),
        "{}",
        text(&result)
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_job_still_starting_can_be_followed_and_cancelled() {
    let scratch = Scratch::new("render-starting");
    captions_project(&scratch.0);
    let client = connect(&scratch.0).await;
    // `render_start` answers `queued` when the job's process has not written its record within
    // the CLI's wait: only its snapshot is there.
    let jobs = scratch.path(".film.tandem.jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let snapshot = jobs.join("j5.project.json");
    std::fs::write(&snapshot, "{}").unwrap();

    let starting = ok(&client, "render_status", json!({"job": "j5"})).await;
    assert_eq!(starting["job"], "j5");
    assert_eq!(starting["state"], "queued");
    let result = call(&client, "render_status", json!({"job": "j5"})).await;
    assert!(text(&result).contains("is starting"), "{}", text(&result));
    // Without `job`, the newest job is the one still starting, not an older record (#135).
    job_record(&scratch.0, "j1", "done", None);
    let newest = ok(&client, "render_status", json!({})).await;
    assert_eq!(newest["job"], "j5");
    assert_eq!(newest["state"], "queued");

    let cancelled = call(&client, "render_cancel", json!({"job": "j5"})).await;
    assert_ne!(cancelled.is_error, Some(true), "{}", text(&cancelled));
    assert_eq!(data(&cancelled)["state"], "queued");
    assert!(
        text(&cancelled).contains("stops as it starts"),
        "{}",
        text(&cancelled)
    );
    assert!(
        jobs.join("j5.cancel").exists(),
        "the cancel waits for the job"
    );

    // Past the CLI's wait and the 30 s a render task gives it, the job never started.
    let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(46);
    std::fs::File::options()
        .write(true)
        .open(&snapshot)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    let never = call(&client, "render_status", json!({"job": "j5"})).await;
    assert_eq!(never.is_error, Some(true));
    let error = &data(&never)["error"];
    assert_eq!(error["code"], "RENDER_FAILED");
    assert_eq!(error["job"], "j5");
    assert!(text(&never).contains("never started"), "{}", text(&never));
    let newest = call(&client, "render_status", json!({})).await;
    assert_eq!(data(&newest)["error"]["job"], "j5");
    // Cancelling it says so too, not that it stops as it starts (#135).
    std::fs::remove_file(jobs.join("j5.cancel")).unwrap();
    let never = call(&client, "render_cancel", json!({"job": "j5"})).await;
    assert_eq!(never.is_error, Some(true));
    let error = &data(&never)["error"];
    assert_eq!(error["code"], "RENDER_FAILED");
    assert_eq!(error["state"], "failed");
    assert!(text(&never).contains("never started"), "{}", text(&never));
    assert!(
        jobs.join("j5.cancel").exists(),
        "it is asked to stop should it start after all"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn render_status_reads_the_jobs_record() {
    let scratch = Scratch::new("render-status");
    captions_project(&scratch.0);
    let client = connect(&scratch.0).await;

    let none = call(&client, "render_status", json!({})).await;
    assert_eq!(data(&none)["error"]["code"], "NOT_FOUND");
    assert!(text(&none).contains("start one with render_start"));

    job_record(&scratch.0, "r1", "done", None);
    let done = ok(&client, "render_status", json!({})).await;
    assert_eq!(done["job"], "r1");
    assert_eq!(done["state"], "done");
    assert_eq!(done["frames"], 60);
    let result = call(&client, "render_status", json!({"job": "r1"})).await;
    let out = scratch.path("film.mp4").display().to_string();
    assert_eq!(
        text(&result),
        format!(
            "Render job r1 is done: wrote {out} (60 frames, 640x360) in 2.0 s, peak memory 210 MB."
        )
    );
    let ended = call(&client, "render_cancel", json!({"job": "r1"})).await;
    assert_eq!(data(&ended)["error"]["code"], "ENDED");

    // A damaged source the render read from (#106) is said after the status.
    let record = scratch.path(".film.tandem.jobs/r1.json");
    let mut job: Value = serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
    job["warnings"] = json!(["the source media/clip.mp4 is damaged from 0:02.500 in the file"]);
    std::fs::write(&record, job.to_string()).unwrap();
    let warned = call(&client, "render_status", json!({"job": "r1"})).await;
    assert_eq!(
        text(&warned),
        format!(
            "Render job r1 is done: wrote {out} (60 frames, 640x360) in 2.0 s, peak memory 210 \
             MB.\n\
             Warning: the source media/clip.mp4 is damaged from 0:02.500 in the file."
        )
    );
    assert_eq!(data(&warned)["warnings"].as_array().map(Vec::len), Some(1));

    job_record(
        &scratch.0,
        "r2",
        "failed",
        Some("cannot open media/gone.mp4"),
    );
    let failed = call(&client, "render_status", json!({"job": "r2"})).await;
    assert_eq!(failed.is_error, Some(true));
    let error = &data(&failed)["error"];
    assert_eq!(error["code"], "RENDER_FAILED");
    assert_eq!(error["job"], "r2");
    assert_eq!(
        text(&failed),
        format!(
            "Render job r2 failed: cannot open media/gone.mp4. Nothing was written to {out}; \
             a file already there is as it was."
        )
    );

    // A running record that no process holds is a render that was killed.
    job_record(&scratch.0, "r3", "running", None);
    let killed = call(&client, "render_status", json!({"job": "r3"})).await;
    assert_eq!(data(&killed)["error"]["code"], "RENDER_FAILED");
    assert_eq!(data(&killed)["error"]["state"], "failed");

    for job in ["nope", "../r1"] {
        let missing = call(&client, "render_status", json!({"job": job})).await;
        assert_eq!(data(&missing)["error"]["code"], "NOT_FOUND", "{job}");
    }
    let no_job = call(&client, "render_cancel", json!({})).await;
    assert_eq!(data(&no_job)["error"]["code"], "BAD_INPUT");
    client.cancel().await.unwrap();
}

/// A text clip's style fields that only subtitle tracks use are valid but do nothing: the edit
/// goes through with a warning, and `validate` lists them as warnings (#150).
#[tokio::test]
async fn caption_only_style_fields_on_a_title_warn() {
    let scratch = Scratch::new("unused-style");
    let client = connect(&scratch.0).await;
    ok(&client, "new_project", json!({"name": "film"})).await;
    ok(
        &client,
        "add_track",
        json!({"track": {"id": "t_title", "kind": "text"}}),
    )
    .await;
    let added = call(
        &client,
        "add_text",
        json!({"track": "t_title", "clip": {"text": "Hello", "start": 0, "duration": 2,
            "style": {"size": 96, "y": 0.15}}}),
    )
    .await;
    assert_ne!(added.is_error, Some(true), "{}", text(&added));
    assert_eq!(
        text(&added),
        "Done (rev 2). Created c_1.\nWarning: $.tracks[0].clips[0].style.y: text clip c_1: \
         style.y is for subtitle tracks and does nothing here; place the title with position"
    );
    let warnings = &data(&added)["warnings"];
    assert_eq!(warnings.as_array().map(Vec::len), Some(1), "{warnings}");
    assert_eq!(warnings[0]["code"], "UNUSED_FIELD");

    // set_text names each field it sets that does nothing.
    let set = ok(
        &client,
        "set_text",
        json!({"id": "c_1", "style": {"size": 96, "uppercase": true, "max_chars": 12}}),
    )
    .await;
    let fields: Vec<&str> = set["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        fields,
        [
            "$.tracks[0].clips[0].style.uppercase",
            "$.tracks[0].clips[0].style.max_chars"
        ]
    );

    // An edit that does not touch the title does not repeat them.
    let other = ok(&client, "set_settings", json!({"background": "#101014"})).await;
    assert_eq!(other["warnings"], json!([]), "{other}");

    // validate: still valid, with the fields as warnings.
    let checked = call(&client, "validate", json!({})).await;
    let checked_text = text(&checked);
    assert_eq!(data(&checked)["valid"], true, "{checked_text}");
    assert_eq!(data(&checked)["warnings"].as_array().map(Vec::len), Some(2));
    assert!(
        checked_text.starts_with("film.tandem.json is valid.\nWarning: "),
        "{checked_text}"
    );
    assert!(
        checked_text.contains(
            "style.max_chars is for subtitle tracks and does nothing here; \
                               break the lines with \\n"
        ),
        "{checked_text}"
    );
    client.cancel().await.unwrap();
}

/// Text far too large, an outline wider than its text and a huge scale are refused, naming the
/// limit, instead of drawing nothing (#145).
#[tokio::test]
async fn out_of_range_text_sizes_are_refused() {
    let scratch = Scratch::new("style-bounds");
    let client = connect(&scratch.0).await;
    ok(&client, "new_project", json!({"name": "film"})).await;
    ok(
        &client,
        "add_track",
        json!({"track": {"id": "t_title", "kind": "text"}}),
    )
    .await;
    ok(
        &client,
        "add_track",
        json!({"track": {"id": "t_subs", "kind": "subtitle"}}),
    )
    .await;
    let refused = |out: &rmcp::model::CallToolResult, limit: &str| {
        assert_eq!(out.is_error, Some(true), "{}", text(out));
        assert_eq!(data(out)["error"]["code"], "INVALID", "{}", text(out));
        assert!(text(out).contains(limit), "{}", text(out));
    };
    let big = call(
        &client,
        "add_text",
        json!({"track": "t_title", "clip": {"text": "Hello", "start": 0, "duration": 2,
            "style": {"size": 1e7}}}),
    )
    .await;
    refused(&big, "size must be at most 4 times the output height");

    ok(
        &client,
        "add_text",
        json!({"track": "t_title", "clip": {"text": "Hello", "start": 0, "duration": 2,
            "style": {"size": 40}}}),
    )
    .await;
    let outline = call(
        &client,
        "set_text",
        json!({"id": "c_1", "style": {"size": 40, "outline": 1e5}}),
    )
    .await;
    refused(&outline, "outline must be at most the text size (40 px)");
    let scale = call(
        &client,
        "set_clip",
        json!({"id": "c_1", "transform": {"scale": 1e4}}),
    )
    .await;
    refused(&scale, "scale must be at most 20");

    let captions = call(
        &client,
        "set_track",
        json!({"id": "t_subs", "style": {"size": 1e7}}),
    )
    .await;
    refused(
        &captions,
        "$.tracks[1].style.size: size must be at most 4 times",
    );
    client.cancel().await.unwrap();
}

/// The style a subtitle track has in the project file.
fn track_style(dir: &Path, track: &str) -> Value {
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("film.tandem.json")).unwrap())
            .unwrap();
    project["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == track)
        .unwrap()["style"]
        .clone()
}

#[tokio::test]
async fn style_captions_gives_a_track_a_preset_sized_for_the_project() {
    let scratch = Scratch::new("style-captions");
    let client = connect(&scratch.0).await;
    ok(
        &client,
        "new_project",
        json!({"name": "film", "preset": "horizontal"}),
    )
    .await;
    ok(
        &client,
        "add_asset",
        json!({"asset": {"id": "a_font", "kind": "font", "path": "fonts/Inter.ttf"}}),
    )
    .await;
    ok(
        &client,
        "add_track",
        json!({"track": {"id": "t_subs", "kind": "subtitle",
            "style": {"font": "a_font", "size": 30, "color": "#00FF00"}}}),
    )
    .await;
    let settings = tandemcut_core::Project::new(tandemcut_core::Preset::Horizontal, 30.0).settings;
    for preset in tandemcut_core::caption::PRESETS {
        let styled = call(&client, "style_captions", json!({"preset": preset})).await;
        assert_ne!(styled.is_error, Some(true), "{}", text(&styled));
        assert!(
            text(&styled).starts_with(&format!(
                "Styled t_subs with the {preset} preset. Done (rev"
            )),
            "{}",
            text(&styled)
        );
        // The same style `tandemcut subs style` writes: sized for 1080 px high, font kept.
        let expected = tandemcut_core::caption::preset(
            preset,
            &settings,
            Some(&serde_json::from_value(json!({"font": "a_font"})).unwrap()),
        )
        .unwrap();
        let written: tandemcut_core::Style =
            serde_json::from_value(track_style(&scratch.0, "t_subs")).unwrap();
        assert_eq!(written, expected, "{preset}");
    }
    assert_eq!(
        track_style(&scratch.0, "t_subs")["size"],
        36,
        "boxed at 1080 px"
    );
    // One change, one undo step.
    let undone = ok(&client, "undo", json!({})).await;
    assert_eq!(
        undone["changes"].as_array().map(Vec::len),
        Some(1),
        "{undone}"
    );
    assert_eq!(
        track_style(&scratch.0, "t_subs")["size"],
        47,
        "bold-highlight again"
    );

    // Several subtitle tracks: the agent names one.
    ok(
        &client,
        "add_track",
        json!({"track": {"id": "t_en", "kind": "subtitle"}}),
    )
    .await;
    for (args, code, says) in [
        (
            json!({"preset": "bold-highlight"}),
            "BAD_INPUT",
            "several subtitle tracks (t_subs, t_en)",
        ),
        (
            json!({"preset": "loud"}),
            "BAD_INPUT",
            "use one of clean, bold-highlight, boxed",
        ),
        (json!({}), "BAD_INPUT", "preset is required"),
        (
            json!({"preset": "clean", "track": "t_1"}),
            "NOT_FOUND",
            "no subtitle track",
        ),
    ] {
        let result = call(&client, "style_captions", args.clone()).await;
        assert_eq!(result.is_error, Some(true), "{args}");
        assert_eq!(
            data(&result)["error"]["code"],
            code,
            "{args}: {}",
            text(&result)
        );
        assert!(text(&result).contains(says), "{args}: {}", text(&result));
    }
    ok(
        &client,
        "style_captions",
        json!({"preset": "clean", "track": "t_en"}),
    )
    .await;
    assert_eq!(track_style(&scratch.0, "t_en")["max_chars"], 32);
    assert_eq!(track_style(&scratch.0, "t_en").get("font"), None);
}

#[tokio::test]
async fn style_captions_without_a_subtitle_track_says_how_to_add_one() {
    let scratch = Scratch::new("style-captions-none");
    let client = connect(&scratch.0).await;
    ok(&client, "new_project", json!({"name": "film"})).await;
    let result = call(&client, "style_captions", json!({"preset": "boxed"})).await;
    assert_eq!(data(&result)["error"]["code"], "NOT_FOUND");
    assert!(
        text(&result).contains("add one with add_track"),
        "{}",
        text(&result)
    );
}

/// Like every edit, `style_captions` answers `READ_FIRST` on a connection that has not read the
/// project, whatever its tracks are; it keeps an installed font family as well as a font asset,
/// and style fields this version does not know (#163); a call that changes nothing says only
/// that (#157).
#[tokio::test]
async fn style_captions_reads_first_and_keeps_the_family() {
    // Without a project to open, it says so, as every edit does, rather than asking for a read
    // that cannot happen.
    let empty = Scratch::new("style-captions-no-project");
    let client = connect(&empty.0).await;
    for (tool, args) in [
        ("style_captions", json!({"preset": "clean"})),
        ("set_track", json!({"id": "t_1", "name": "x"})),
    ] {
        let none = call(&client, tool, args).await;
        assert_eq!(
            data(&none)["error"]["code"],
            "NO_PROJECT",
            "{tool}: {}",
            text(&none)
        );
    }
    drop(client);

    let scratch = Scratch::new("style-captions-family");
    let path = scratch.path("film.tandem.json");
    let project = tandemcut_core::Project::new(tandemcut_core::Preset::Horizontal, 30.0);
    tandemcut_core::write_new_file(&path, &project).unwrap();
    let client = connect(&scratch.0).await;
    // No subtitle track yet, then two, then a track that does not exist: the read comes first.
    let blind = call(&client, "style_captions", json!({"preset": "clean"})).await;
    assert_eq!(
        data(&blind)["error"]["code"],
        "READ_FIRST",
        "{}",
        text(&blind)
    );
    for id in ["t_en", "t_de"] {
        person(
            &scratch,
            "add_track",
            json!({"track": {"id": id, "kind": "subtitle",
                "style": {"family": "Helvetica", "size": 30, "extra_field": 7}}}),
        );
    }
    let before = std::fs::read_to_string(&path).unwrap();
    for args in [
        json!({"preset": "clean"}),
        json!({"preset": "clean", "track": "t_9"}),
    ] {
        let blind = call(&client, "style_captions", args.clone()).await;
        assert_eq!(data(&blind)["error"]["code"], "READ_FIRST", "{args}");
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

    ok(&client, "summary", json!({})).await;
    let styled = call(
        &client,
        "style_captions",
        json!({"preset": "boxed", "track": "t_en"}),
    )
    .await;
    assert!(
        text(&styled).starts_with("Styled t_en with the boxed preset. Done (rev"),
        "{}",
        text(&styled)
    );
    let style = track_style(&scratch.0, "t_en");
    assert_eq!(style["family"], "Helvetica", "{style}");
    assert_eq!(style["extra_field"], 7, "{style}");
    assert_eq!(style["size"], 36, "{style}");
    let again = call(
        &client,
        "style_captions",
        json!({"preset": "boxed", "track": "t_en"}),
    )
    .await;
    assert_ne!(again.is_error, Some(true), "{}", text(&again));
    assert!(
        text(&again).starts_with("Nothing changed"),
        "{}",
        text(&again)
    );
    client.cancel().await.unwrap();
}

/// The project's output size, read from its file.
fn size(scratch: &Scratch) -> (u64, u64) {
    let file = std::fs::read_to_string(scratch.path("film.tandem.json")).unwrap();
    let project: Value = serde_json::from_str(&file).unwrap();
    let settings = &project["settings"];
    (
        settings["width"].as_u64().unwrap(),
        settings["height"].as_u64().unwrap(),
    )
}

#[tokio::test]
async fn set_settings_takes_a_size_by_preset_name() {
    let scratch = Scratch::new("settings-preset");
    let client = connect(&scratch.0).await;
    ok(
        &client,
        "new_project",
        json!({"name": "film", "preset": "vertical"}),
    )
    .await;
    assert_eq!(size(&scratch), (1080, 1920));
    for (preset, expected) in [
        ("square", (1080, 1080)),
        ("horizontal", (1920, 1080)),
        ("vertical", (1080, 1920)),
    ] {
        let set = call(&client, "set_settings", json!({"preset": preset})).await;
        assert_ne!(set.is_error, Some(true), "{preset}: {}", text(&set));
        assert_eq!(size(&scratch), expected, "{preset}");
    }

    // In a batch too, next to another setting.
    ok(
        &client,
        "apply_batch",
        json!({"ops": [{"op": "set_settings", "args": {"preset": "square", "fps": 25}}]}),
    )
    .await;
    assert_eq!(size(&scratch), (1080, 1080));
    let fps = || {
        let file = std::fs::read_to_string(scratch.path("film.tandem.json")).unwrap();
        let project: Value = serde_json::from_str(&file).unwrap();
        project["settings"]["fps"].as_f64()
    };
    assert_eq!(fps(), Some(25.0));

    // A null preset is no preset: the other settings still change, and the size stays.
    ok(&client, "set_settings", json!({"preset": null, "fps": 30})).await;
    assert_eq!(fps(), Some(30.0));
    assert_eq!(size(&scratch), (1080, 1080));

    let file = || std::fs::read_to_string(scratch.path("film.tandem.json")).unwrap();
    let before = file();
    for (args, says) in [
        (
            json!({"preset": "square", "width": 720}),
            "give either preset or width and height, not both",
        ),
        (
            json!({"preset": "portrait"}),
            "unknown preset \"portrait\"; use vertical, horizontal, square",
        ),
        (json!({"preset": 3}), "preset must be a string"),
    ] {
        let result = call(&client, "set_settings", args.clone()).await;
        assert_eq!(result.is_error, Some(true), "{args}");
        assert_eq!(data(&result)["error"]["code"], "BAD_INPUT", "{args}");
        assert!(text(&result).contains(says), "{args}: {}", text(&result));
    }
    assert_eq!(file(), before, "nothing changed");
    client.cancel().await.unwrap();
}
