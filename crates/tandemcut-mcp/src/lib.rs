//! The TandemCut MCP server (D9): every `tandemcut-core` operation as a tool, plus `summary`,
//! `get_project`, `history`, `undo` and `redo`, over stdio.
//!
//! One connection is one [`Session`]: its changes are logged as `agent:<client name>` (or
//! `TANDEMCUT_ACTOR`) under one session ID, so `undo {"session": "this"}` takes back everything
//! the agent did. Edits go through the same write protocol as the CLI and the app (D7), so a
//! stale edit is a `CONFLICT` tool error that shows the other side's change, never an overwrite.
//!
//! Tool results stay small: a line or two of text for the model, and the same facts as
//! `structuredContent` (`{"ok": true, ...}` or `{"ok": false, "error": {"code", "message", ...}}`).
//! `add_media` probes files and adds them through the same planner as `tandemcut add`
//! (`tandemcut_core::adding`). `preview_frame` and `contact_sheet` also return a JPEG, at most
//! [`MAX_PICTURE_WIDTH`] wide, as an image the agent sees inline. `transcribe` runs
//! `tandemcut transcribe` ([`Options::program`]) in the background as a job, since it takes
//! minutes, and `transcribe_status` follows it (`tandemcut_core::transcribe_job`).

mod base64;
mod lines;
mod render;
mod tools;

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CancelTaskParams, CreateTaskResult, GetTaskParams,
    GetTaskResult, Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities,
    ServerConfig, Tool, UpdateTaskParams,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::task_manager::{TaskManager, TaskOptions};
use rmcp::{ErrorData, ServerHandler, ServiceExt};
use serde_json::{Map, Value, json};
use tandemcut_core::adding;
use tandemcut_core::canonical::normalize_numbers;
use tandemcut_core::summary::summarize;
use tandemcut_core::time::format_time;
use tandemcut_core::transcribe_job::{self, TranscribeJob, TranscribeJobs};
use tandemcut_core::{
    Actor, ActorFilter, Applied, ApplyError, AssetKind, Change, Conflict, Issue, LoadError, Op,
    Preset, Project, Selector, Session, Track, TrackKind, history,
};
use tandemcut_media::encode_jpeg;
use tandemcut_render::{MOST_ON_A_SHEET, contact_sheet, size_for_width, still, video_files};

pub use tools::OP_TOOLS;

/// Longest text `get_project` returns; past it, the agent should ask for one item or use
/// `summary`, so one call cannot fill its context.
pub const MAX_OUTPUT_CHARS: usize = 60_000;

/// Largest size, either way, of a number in a tool's arguments. Far past any time, size or
/// level a project uses, and small enough that sums of such numbers stay finite and short when
/// a message repeats them (#63).
pub const MAX_ARG_NUMBER: f64 = 1e9;

/// The end of an undo conflict whose later change is not listed.
const UNDO_LATER_FIRST: &str = "Nothing was changed. Undo the later change first, or keep both.";

/// Widest picture `preview_frame` and `contact_sheet` return: Claude Code limits how much a
/// tool's result may hold, and a frame this wide shows an edit clearly.
pub const MAX_PICTURE_WIDTH: u32 = 960;

/// Narrowest picture they return: the narrowest the render makes.
const MIN_PICTURE_WIDTH: u32 = 16;

/// What `READ_FIRST` says to an edit: every way the agent can read the project counts.
const READ_FIRST: &str = "read the project first with summary, get_project or open_project; then \
edit with the rev it shows as base, or undo or redo";

/// What `READ_FIRST` says to an undo or redo, which `history` is enough for (#142).
const READ_FIRST_UNDO: &str = "read the project or its changes first with history, summary, \
get_project or open_project; then undo or redo";

/// Number fields of the operations and of the objects they carry. Only these are checked
/// against [`MAX_ARG_NUMBER`]: a field the format does not know is kept as it is, whatever it
/// holds (project format, rule 4).
const NUMBER_FIELDS: &[&str] = &[
    "start",
    "end",
    "in",
    "out",
    "duration",
    "at",
    "index",
    "volume",
    "opacity",
    "fade_in",
    "fade_out",
    "scale",
    "x",
    "y",
    "rotation",
    "size",
    "outline",
    "padding",
    "max_chars",
    "width",
    "height",
    "fps",
    "sample_rate",
    "time",
];

/// Objects, and lists of objects, whose number fields are checked too. `animation` is not one:
/// its `in` and `out` are names, not times.
const OBJECT_FIELDS: &[&str] = &[
    "asset",
    "track",
    "clip",
    "caption",
    "captions",
    "words",
    "marker",
    "transform",
    "position",
    "style",
    "box",
    "transition_in",
];

const INSTRUCTIONS: &str = "TandemCut edits a video project file (*.tandem.json) that a person \
may be editing at the same time in the TandemCut app. Start with `summary`: it shows the tracks, \
clips and captions with their IDs, and the current `rev`. Times in tool arguments are seconds. \
Pass the `rev` you read as `base` on every edit. If the person changed the same thing since, the \
edit fails with CONFLICT and shows their change: read the project again and decide again, rather \
than redoing your edit over theirs. A locked track belongs to the person; ask before unlocking \
it. Use `apply_batch` for several edits that belong together, so they undo as one. Your changes \
are logged under your name: `undo {}` takes back your newest change, and `undo {\"session\": \
\"this\"}` everything you did. Check the edit with `preview_frame` or `contact_sheet` before you \
render; `render_start` renders in the background and `render_status` follows it.";

/// Where the server finds its project and who it says made the changes.
#[derive(Debug, Clone)]
pub struct Options {
    /// The folder the server runs in: `new_project` creates files here, relative paths start
    /// here, and without `project` the only `*.tandem.json` here is used.
    pub dir: PathBuf,
    /// The project file to work on. Default: the only `*.tandem.json` in `dir`.
    pub project: Option<PathBuf>,
    /// The author in the log. Default: `agent:<the client's name>`.
    pub actor: Option<Actor>,
    /// The `tandemcut` program, which `transcribe` runs in the background. Without it the
    /// server offers no transcriptions; `tandemcut mcp` passes itself.
    pub program: Option<PathBuf>,
    /// Folders outside `dir` whose media the agent may use too, such as a shared music folder:
    /// `tandemcut mcp --allow-media <folder>` (#117), each with everything under it. Every other
    /// file outside `dir` is refused, a project's own folder included when it is outside `dir`.
    pub allow_media: Vec<PathBuf>,
}

/// Serves the tools on stdin and stdout until the client disconnects.
pub fn run_stdio(options: Options) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(serve(options, tokio::io::stdin(), tokio::io::stdout()))
}

/// Serves the tools on `input` and `output`, one JSON-RPC message per line, until the client
/// disconnects. A line that is not valid JSON gets a parse error naming the problem (#68).
pub async fn serve<R, W>(options: Options, input: R, mut output: W) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use tokio::io::AsyncWriteExt;

    let (to_server, server_input) = tokio::io::duplex(1 << 16);
    let (server_output, from_server) = tokio::io::duplex(1 << 16);
    // Bounded, so a client that stops reading holds up its own input instead of growing memory.
    let (replies, mut outgoing) = tokio::sync::mpsc::channel(64);
    let screen = tokio::spawn(lines::screen(input, to_server, replies.clone()));
    let lines = tokio::spawn(lines::lines_of(from_server, replies));
    let writer = tokio::spawn(async move {
        while let Some(line) = outgoing.recv().await {
            output.write_all(&line).await?;
            output.flush().await?;
        }
        std::io::Result::Ok(())
    });
    let served = async {
        let service = Server::new(options)
            .serve((server_input, server_output))
            .await?;
        service.waiting().await?;
        anyhow::Ok(())
    }
    .await;
    // The server has stopped: its last lines are written once its output ends, then reading
    // the client stops too.
    let _ = lines.await;
    screen.abort();
    let _ = writer.await;
    served
}

/// The MCP server. Cheap to clone; clones share one session.
#[derive(Clone)]
pub struct Server {
    inner: Arc<Inner>,
}

struct Inner {
    tools: Vec<Tool>,
    state: Mutex<State>,
    /// The connection's MCP tasks: `render` for a client that declared the tasks extension.
    tasks: TaskManager,
}

impl Server {
    pub fn new(options: Options) -> Server {
        Server {
            inner: Arc::new(Inner {
                tools: tools::all(),
                state: Mutex::new(State {
                    dir: options.dir,
                    path: options.project,
                    actor: options.actor,
                    program: options.program,
                    allow_media: options.allow_media,
                    session: None,
                    seen_rev: None,
                    read_history: false,
                }),
                tasks: TaskManager::new(),
            }),
        }
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tasks()
                .build(),
        )
        .with_server_info(Implementation::new("tandemcut", env!("CARGO_PKG_VERSION")))
        .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.inner.tools.clone()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.to_string();
        if !self.inner.tools.iter().any(|t| t.name == name) {
            return Err(ErrorData::invalid_params(
                format!("unknown tool {name:?}"),
                None,
            ));
        }
        let args = request.arguments.unwrap_or_default();
        let client = context.client_info().map(|info| info.name);
        let inner = Arc::clone(&self.inner);
        let with_tasks = context
            .client_capabilities()
            .is_some_and(|caps| caps.supports_tasks());
        if name == "render" && with_tasks {
            return self.render_task(args, context).await;
        }
        // Edits take the file lock and may wait for it, so they run off the async thread.
        let result = tokio::task::spawn_blocking(move || {
            let mut state = inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.call(&name, args, client.as_deref())
        })
        .await
        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        let jpeg = result.as_ref().ok().and_then(|reply| reply.jpeg.clone());
        let mut result = render::tool_result(result);
        if let Some(jpeg) = jpeg {
            result.content.push(rmcp::model::ContentBlock::image(
                base64::encode(&jpeg),
                "image/jpeg",
            ));
        }
        Ok(result.into())
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        Ok(GetTaskResult::new(
            self.inner.tasks.get_task(&request.task_id)?,
        ))
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.inner
            .tasks
            .update_task(&request.task_id, request.input_responses)
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.inner.tasks.cancel_task(&request.task_id)
    }
}

impl Server {
    /// `render` for a client with MCP tasks: starts the job as `render_start` does and returns
    /// a task that follows it to its end (#30). A render that cannot start is the tool's own
    /// error, at once, not a task.
    async fn render_task(
        &self,
        args: Map<String, Value>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let inner = Arc::clone(&self.inner);
        let started = tokio::task::spawn_blocking(move || {
            let mut state = inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.render_start(&Args(args))
        })
        .await
        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        let (job, project) = match started {
            Ok(started) => started,
            Err(failure) => return Ok(render::tool_result(Err(failure)).into()),
        };
        let status = format!("render job {} started", job.id);
        let token = context.meta.get_progress_token();
        let peer = context.peer.clone();
        let options = TaskOptions::new()
            .with_ttl_ms(render::TASK_TTL_MS)
            .with_poll_interval_ms(1000)
            .with_status_message(status);
        let task = self.inner.tasks.spawn(options, move |ctx| {
            Box::pin(render::follow(job, project, ctx, peer, token))
        });
        Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
    }
}

/// A successful tool call: text for the model and the same facts as structured content, and a
/// picture from the picture tools.
struct Reply {
    text: String,
    data: Map<String, Value>,
    jpeg: Option<Vec<u8>>,
}

impl Reply {
    fn new(text: impl Into<String>) -> Reply {
        Reply {
            text: text.into(),
            data: Map::new(),
            jpeg: None,
        }
    }

    fn with(mut self, key: &str, value: Value) -> Reply {
        self.data.insert(key.to_owned(), value);
        self
    }

    fn picture(mut self, jpeg: Vec<u8>) -> Reply {
        self.jpeg = Some(jpeg);
        self
    }
}

/// One file an `add_media` call added: its asset, how long it lasts as a clip, and where its
/// clip went when a track was given (#151).
struct AddedMedia {
    asset: String,
    kind: AssetKind,
    /// Seconds: the file's own length, or [`adding::IMAGE_SECONDS`] for an image; `None` when
    /// the probe found none (a font, or a stream of unknown length).
    length: Option<f64>,
    /// Whether the plan puts it on a track as a clip.
    has_clip: bool,
    /// The clip's ID, and where it begins and ends, read from the project after the change.
    clip: Option<String>,
    span: Option<(f64, f64)>,
}

impl AddedMedia {
    /// The line the reply gives for it, with times as `summary` writes them.
    fn line(&self) -> String {
        let image = self.kind == AssetKind::Image;
        match (&self.clip, self.span, self.length) {
            (Some(clip), Some((start, end)), _) => {
                let span = format!(
                    "{clip} {}–{} {}",
                    format_time(start),
                    format_time(end),
                    self.asset
                );
                if image {
                    format!("{span} (an image, {} s)", adding::IMAGE_SECONDS)
                } else {
                    format!("{span} ({} long)", format_time(end - start))
                }
            }
            _ if image => format!(
                "{} is an image: {} s as a clip",
                self.asset,
                adding::IMAGE_SECONDS
            ),
            (_, _, Some(length)) => format!("{} {} long", self.asset, format_time(length)),
            (_, _, None) => format!(
                "{} has no length ({})",
                self.asset,
                adding::article(self.kind)
            ),
        }
    }

    fn data(&self) -> Value {
        let mut entry = json!({
            "asset": self.asset,
            "kind": self.kind,
            "length": self.length,
        });
        if let (Some(clip), Some((start, end))) = (&self.clip, self.span) {
            entry["clip"] = json!(clip);
            entry["start"] = json!(start);
            entry["end"] = json!(end);
        }
        entry
    }
}

/// What an add's operations add, file by file: the probe gives the lengths, the plan which
/// files become clips. Where the clips went is read from the project once the change is made.
fn added_media(ops: &[Op], probed: &[adding::Probed]) -> Vec<AddedMedia> {
    let mut added: Vec<AddedMedia> = Vec::new();
    for op in ops {
        match op {
            Op::AddAsset { asset, .. } => {
                let Some(file) = probed.get(added.len()) else {
                    continue;
                };
                added.push(AddedMedia {
                    asset: asset
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    kind: file.kind,
                    length: if file.kind == AssetKind::Image {
                        Some(adding::IMAGE_SECONDS)
                    } else {
                        file.duration.filter(|d| *d > 0.0)
                    },
                    has_clip: false,
                    clip: None,
                    span: None,
                });
            }
            Op::AddClip { .. } => {
                if let Some(last) = added.last_mut() {
                    last.has_clip = true;
                }
            }
            _ => {}
        }
    }
    added
}

/// A failed tool call: `error` is `{"code", "message", ...}`; `text` explains it to the model.
struct Failure {
    text: String,
    error: Value,
}

impl Failure {
    fn new(code: &str, message: impl Into<String>) -> Failure {
        let message = message.into();
        Failure {
            text: message.clone(),
            error: json!({"code": code, "message": message}),
        }
    }

    fn bad_input(message: impl Into<String>) -> Failure {
        Failure::new("BAD_INPUT", message)
    }
}

type Outcome = Result<Reply, Failure>;

struct State {
    dir: PathBuf,
    path: Option<PathBuf>,
    actor: Option<Actor>,
    program: Option<PathBuf>,
    allow_media: Vec<PathBuf>,
    session: Option<Session>,
    /// The revision the agent last saw: read with `summary`, `get_project` or `open_project`, or
    /// reached by its own write when nothing else changed in between. The default `base`, so an
    /// edit without one is still checked against what the agent knows, never against a newer
    /// file the session picked up on the way.
    seen_rev: Option<u64>,
    /// Whether the agent has read `history` over this connection: enough for undo and redo,
    /// which need to know whose change is newest and not what the project holds (#142).
    read_history: bool,
}

impl State {
    fn call(&mut self, name: &str, args: Map<String, Value>, client: Option<&str>) -> Outcome {
        let args = Args(args);
        match name {
            "apply_batch" => self.apply_batch(args, client),
            "new_project" => self.new_project(&args),
            "open_project" => self.open_project(&args, client),
            "summary" => self.summary(client),
            "get_project" => self.get_project(&args, client),
            "validate" => self.validate(),
            "preview_frame" => self.preview_frame(&args),
            "contact_sheet" => self.contact_sheet(&args),
            "add_media" => self.add_media(&args, client),
            "style_captions" => self.style_captions(&args, client),
            "transcribe" => self.transcribe(&args, client),
            "transcribe_status" => self.transcribe_status(&args),
            "render" | "render_start" => {
                let (job, _) = self.render_start(&args)?;
                render::status_reply(&job, None)
            }
            "render_status" => self.render_status(&args),
            "render_cancel" => self.render_cancel(&args),
            "history" => self.history(&args, client),
            "undo" => self.undo(&args, client),
            "redo" => {
                self.read_first()?;
                self.take_back(client, "Redid", Session::redo)
            }
            op => self.edit(op, args, client),
        }
    }

    /// The project file: the one opened or created, `--project`, or the only one in the folder.
    fn path(&self) -> Result<PathBuf, Failure> {
        if let Some(path) = &self.path {
            return Ok(path.clone());
        }
        tandemcut_core::find_project(&self.dir).map_err(|e| {
            Failure::new(
                "NO_PROJECT",
                format!("{e}. Call open_project with a file, or new_project to start one."),
            )
        })
    }

    /// After this connection's own write that took the file from `from` to `rev`: the agent knows
    /// the file at `rev` only if every change after `from` is its own.
    fn advance_seen(&mut self, from: u64, rev: u64) {
        let Some(session) = &self.session else {
            return;
        };
        let only_ours = tandemcut_core::log::read(&tandemcut_core::log::log_path(session.path()))
            .is_ok_and(|log| {
                log.iter()
                    .filter(|r| r.rev > from && r.rev <= rev)
                    .all(|r| r.session.as_deref() == Some(session.id()))
            });
        if only_ours {
            self.seen_rev = Some(rev);
        }
    }

    /// A `*.tandem.json` file inside the server's folder, checked before anything is opened or
    /// locked: the agent cannot reach other files through `open_project`.
    fn project_in_dir(&self, given: &str) -> Result<PathBuf, Failure> {
        let outside = || {
            Failure::bad_input(format!(
                "{given:?} is not a *.tandem.json file inside the folder the server runs in ({})",
                self.dir.display()
            ))
        };
        if !given.ends_with(".tandem.json") {
            return Err(outside());
        }
        let dir = self
            .dir
            .canonicalize()
            .map_err(|e| Failure::new("ERROR", format!("cannot read the server's folder: {e}")))?;
        let path = self
            .dir
            .join(given)
            .canonicalize()
            .map_err(|_| Failure::new("NOT_FOUND", format!("{given} does not exist")))?;
        let named_right = path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with(".tandem.json"));
        if !path.starts_with(&dir) || !named_right || !path.is_file() {
            return Err(outside());
        }
        Ok(path)
    }

    fn session(&mut self, client: Option<&str>) -> Result<&mut Session, Failure> {
        if self.session.is_none() {
            let path = self.path()?;
            let actor = self.actor.clone().unwrap_or_else(|| client_actor(client));
            let session =
                Session::open(&path, actor).map_err(|e| apply_failure(e, Some((&path, false))))?;
            self.path = Some(path);
            self.session = Some(session);
        }
        Ok(self.session.as_mut().expect("opened above"))
    }

    /// Undo and redo act on what the agent knows, like edits, so they need a read first: an
    /// agent that has not read cannot know whose change is newest (#63). `history` shows exactly
    /// that, so it counts here, though not for edits: after a restart the agent reads `history`
    /// to find its old session and undoes it with no other read (#142).
    fn read_first(&self) -> Result<(), Failure> {
        if self.seen_rev.is_some() || self.read_history {
            Ok(())
        } else {
            Err(Failure::new("READ_FIRST", READ_FIRST_UNDO))
        }
    }

    fn edit(&mut self, op: &str, args: Args, client: Option<&str>) -> Outcome {
        let (op, base) = parse_op(op, args.0)?;
        self.apply(vec![op], base, client)
    }

    fn apply_batch(&mut self, args: Args, client: Option<&str>) -> Outcome {
        let base = args.base()?;
        let Some(Value::Array(items)) = args.0.get("ops") else {
            return Err(Failure::bad_input(
                "ops must be a list of {\"op\": ..., \"args\": {...}}",
            ));
        };
        if items.is_empty() {
            return Err(Failure::bad_input("ops is empty; give at least one"));
        }
        let mut ops = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            let at = |f: Failure| Failure::bad_input(format!("ops[{i}]: {}", f.text));
            let name = item.get("op").and_then(Value::as_str).unwrap_or_default();
            if !OP_TOOLS.contains(&name) {
                return Err(at(Failure::bad_input(format!(
                    "unknown op {name:?}; use one of the edit tool names, such as trim_clip"
                ))));
            }
            let Some(Value::Object(op_args)) = item.get("args") else {
                return Err(at(Failure::bad_input("args must be an object")));
            };
            if op_args.contains_key("base") {
                return Err(at(Failure::bad_input(
                    "give base once, next to ops, not inside each operation",
                )));
            }
            ops.push(parse_op(name, op_args.clone()).map_err(at)?.0);
        }
        self.apply(ops, base, client)
    }

    /// Sets a subtitle track's style to a caption preset, as one `set_track`: the same style
    /// `tandemcut subs style` writes, scaled to the output height, keeping the track's font
    /// (#148).
    fn style_captions(&mut self, args: &Args, client: Option<&str>) -> Outcome {
        let base = args.base()?;
        let presets = tandemcut_core::caption::PRESETS.join(", ");
        let name = args
            .string("preset")?
            .ok_or_else(|| Failure::bad_input(format!("preset is required: one of {presets}")))?;
        if !tandemcut_core::caption::PRESETS.contains(&name.as_str()) {
            return Err(Failure::bad_input(format!(
                "unknown preset {name:?}; use one of {presets}"
            )));
        }
        let wanted = args.string("track")?;
        // As `apply` does: a project that cannot be opened says so; then, before the tracks are
        // looked at, a connection that has not read the project reads first.
        let seen = self.seen_rev;
        let session = self.session(client)?;
        if base.or(seen).is_none() {
            return Err(Failure::new("READ_FIRST", READ_FIRST));
        }
        let path = session.path().to_owned();
        let project = session
            .reload()
            .map_err(|e| apply_failure(e, Some((&path, false))))?;
        let subtitles: Vec<&Track> = project
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Subtitle)
            .collect();
        let track = match (&wanted, subtitles.as_slice()) {
            (Some(id), _) => *subtitles.iter().find(|t| &t.id == id).ok_or_else(|| {
                Failure::new("NOT_FOUND", format!("no subtitle track has the ID {id:?}"))
            })?,
            (None, [one]) => *one,
            (None, []) => {
                return Err(Failure::new(
                    "NOT_FOUND",
                    "the project has no subtitle track; add one with add_track",
                ));
            }
            (None, several) => {
                return Err(Failure::bad_input(format!(
                    "several subtitle tracks ({}); choose one with track",
                    several
                        .iter()
                        .map(|t| t.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        };
        let kept = track.style.as_ref();
        let font = kept.and_then(|s| s.font.clone());
        let family = kept.and_then(|s| s.family.clone());
        let style = tandemcut_core::caption::preset(&name, &project.settings, font, family)
            .expect("checked against PRESETS above");
        let id = track.id.clone();
        let mut fields = Map::new();
        fields.insert(
            "style".into(),
            serde_json::to_value(style).expect("a style always serializes"),
        );
        let op = Op::SetTrack(tandemcut_core::ops::SetArgs {
            id: id.clone(),
            fields,
        });
        let mut reply = self.apply(vec![op], base, client)?;
        // A track already in the preset's style: the reply says only that nothing changed.
        if reply.data.get("changed") == Some(&json!(true)) {
            reply.text = format!("Styled {id} with the {name} preset. {}", reply.text);
        }
        Ok(reply)
    }

    fn apply(&mut self, ops: Vec<Op>, base: Option<u64>, client: Option<&str>) -> Outcome {
        // An asset's file is the one way an edit reaches media, and the agent reaches only the
        // media the server lets it (#117).
        let folder = project_folder(&self.path()?)?;
        for asset in added_assets(&ops) {
            let given = asset
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let named = match asset.get("id").and_then(Value::as_str) {
                Some(id) => format!("asset {id} ({given:?})"),
                None => format!("{given:?}"),
            };
            self.fenced(&folder, given, &named)?;
        }
        let seen = self.seen_rev;
        let session = self.session(client)?;
        let base = base
            .or(seen)
            .ok_or_else(|| Failure::new("READ_FIRST", READ_FIRST))?;
        let path = session.path().to_owned();
        let mut text_clips = tandemcut_core::ops::text_clip_ids(&ops);
        let Applied {
            rev,
            created_ids,
            changed,
        } = session
            .apply(ops, base)
            .map_err(|e| apply_failure(e, Some((&path, false))))?;
        // Old problems, and fields the text clips just written set but do not use (#150).
        text_clips.extend(created_ids.iter().cloned());
        let mut warnings = tandemcut_core::validate(session.project());
        warnings.extend(tandemcut_core::unused_fields(
            session.project(),
            Some(&text_clips),
        ));
        self.advance_seen(base, rev);
        let mut text = if changed == 0 {
            format!("Nothing changed: it is already that way, so nothing was logged (rev {rev}).")
        } else {
            format!("Done (rev {rev}).")
        };
        if !created_ids.is_empty() {
            text.push_str(&format!(" Created {}.", created_ids.join(", ")));
        }
        for w in &warnings {
            text.push_str(&format!("\nWarning: {w}"));
        }
        Ok(Reply::new(text)
            .with("rev", json!(rev))
            .with("changed", json!(changed > 0))
            .with("created_ids", json!(created_ids))
            .with("warnings", json!(warnings)))
    }

    fn new_project(&mut self, args: &Args) -> Outcome {
        let name = args.string("name")?.unwrap_or_default();
        let name = name.strip_suffix(".tandem.json").unwrap_or(&name);
        if name.is_empty() {
            return Err(Failure::bad_input("name cannot be empty"));
        }
        if name.contains(['/', '\\']) || name == "." || name == ".." {
            return Err(Failure::bad_input(format!(
                "{name:?} is not a plain name: projects are created in the folder the server \
                 runs in ({})",
                self.dir.display()
            )));
        }
        let preset = match args.string("preset")?.as_deref() {
            None => Preset::Vertical,
            Some(name) => size_preset(name)?,
        };
        let fps = match args.0.get("fps") {
            None | Some(Value::Null) => 30.0,
            Some(v) => {
                check_number(v, "fps")?;
                v.as_f64()
                    .ok_or_else(|| Failure::bad_input("fps must be a number"))?
            }
        };
        let project = Project::new(preset, fps);
        if let Some(issue) = tandemcut_core::validate(&project).first() {
            return Err(Failure::bad_input(issue.to_string()));
        }
        let file = format!("{name}.tandem.json");
        let path = self.dir.join(&file);
        match tandemcut_core::write_new_file(&path, &project) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(Failure::new(
                    "EXISTS",
                    format!(
                        "{file} already exists; open it with open_project or pick another name"
                    ),
                ));
            }
            Err(e) => return Err(Failure::new("ERROR", format!("cannot write {file}: {e}"))),
        }
        self.path = Some(path);
        self.session = None;
        self.seen_rev = Some(0);
        let (w, h) = preset.size();
        Ok(Reply::new(format!(
            "Created and opened {file} ({w}x{h}, {fps} fps, rev 0)."
        ))
        .with("path", json!(file))
        .with("rev", json!(0)))
    }

    fn open_project(&mut self, args: &Args, client: Option<&str>) -> Outcome {
        let Some(given) = args.string("path")? else {
            return Err(Failure::bad_input("path is required"));
        };
        let path = self.project_in_dir(&given)?;
        let (old_path, old_session) = (self.path.take(), self.session.take());
        self.path = Some(path);
        match self.session(client) {
            Ok(session) => {
                let rev = session.project().rev;
                self.seen_rev = Some(rev);
                Ok(Reply::new(format!(
                    "Opened {given} (rev {rev}). Call summary to see what is in it."
                ))
                .with("path", json!(given))
                .with("rev", json!(rev)))
            }
            Err(failure) => {
                self.path = old_path;
                self.session = old_session;
                Err(failure)
            }
        }
    }

    fn summary(&mut self, client: Option<&str>) -> Outcome {
        let session = self.session(client)?;
        let path = session.path().to_owned();
        session
            .reload()
            .map_err(|e| apply_failure(e, Some((&path, false))))?;
        let changes = history::read(&path)
            .map_err(|e| Failure::new("ERROR", format!("cannot read the change log: {e}")))?;
        let mut summary = summarize(session.project(), &changes);
        // Reloading logs nothing, so the project is still the file as it is on disk; a hand edit
        // in it is named the way the CLI names it (#18).
        summary.hand_edit = tandemcut_core::unlogged_edit(&path, session.project())
            .map_err(|e| Failure::new("ERROR", format!("cannot read the change log: {e}")))?;
        let text = tandemcut_core::summary::text(&file_name(&path), &summary, "get_project");
        let rev = session.project().rev;
        self.seen_rev = Some(rev);
        Ok(Reply::new(text).with("rev", json!(rev)))
    }

    fn get_project(&mut self, args: &Args, client: Option<&str>) -> Outcome {
        let id = args.string("id")?;
        let session = self.session(client)?;
        let path = session.path().to_owned();
        let project = session
            .reload()
            .map_err(|e| apply_failure(e, Some((&path, false))))?;
        let rev = project.rev;
        let text = match &id {
            None => tandemcut_core::to_canonical_string(project),
            Some(id) => {
                let found = find_item(project, id).ok_or_else(|| {
                    Failure::new(
                        "NOT_FOUND",
                        format!("no track, clip, caption, asset or marker has the ID {id:?}"),
                    )
                })?;
                let mut out = Map::new();
                out.insert("rev".into(), json!(rev));
                out.extend(found);
                serde_json::to_string_pretty(&Value::Object(out)).expect("JSON always serializes")
            }
        };
        if text.len() > MAX_OUTPUT_CHARS {
            return Err(Failure::new(
                "TOO_LARGE",
                format!(
                    "that is {} characters, more than this tool returns at once ({MAX_OUTPUT_CHARS}). \
                     Call summary for an overview, then get_project with the ID of one track or clip.",
                    text.len()
                ),
            ));
        }
        self.seen_rev = Some(rev);
        Ok(Reply::new(text).with("rev", json!(rev)))
    }

    fn validate(&mut self) -> Outcome {
        let path = self.path()?;
        let file = file_name(&path);
        let (issues, warnings): (Vec<Issue>, Vec<Issue>) = match tandemcut_core::read_file(&path) {
            Ok(project) => (
                tandemcut_core::validate(&project),
                tandemcut_core::unused_fields(&project, None),
            ),
            Err(LoadError::Io { source, .. }) => {
                return Err(Failure::new(
                    "ERROR",
                    format!("cannot read {file}: {source}"),
                ));
            }
            Err(e) => (vec![e.to_issue()], Vec::new()),
        };
        let mut text = if issues.is_empty() {
            format!("{file} is valid.")
        } else {
            let mut lines: Vec<String> = issues.iter().map(ToString::to_string).collect();
            lines.push(format!("{file} has {} problem(s).", issues.len()));
            lines.join("\n")
        };
        // Fields that do nothing do not make the file invalid (#150).
        for w in &warnings {
            text.push_str(&format!("\nWarning: {w}"));
        }
        Ok(Reply::new(text)
            .with("valid", json!(issues.is_empty()))
            .with("issues", json!(issues))
            .with("warnings", json!(warnings)))
    }

    /// Probes the files and adds them as assets, and as clips one after another when a track is
    /// given: one change, one undo step.
    fn add_media(&mut self, args: &Args, client: Option<&str>) -> Outcome {
        let base = args.base()?;
        let files = match args.0.get("files") {
            Some(Value::Array(items)) if !items.is_empty() => items
                .iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>(),
            _ => None,
        }
        .ok_or_else(|| Failure::bad_input("files must be a list of one or more file paths"))?;
        let request = adding::Request {
            to_track: args.string("track")?,
            at: args.number("at")?,
            id: args.string("id")?,
        };
        if request.at.is_some_and(|at| at < 0.0) {
            return Err(Failure::bad_input("at must be 0 or later"));
        }
        if request.at.is_some() && request.to_track.is_none() {
            return Err(Failure::bad_input(
                "at is where the first clip begins; give a track too",
            ));
        }
        let seen = self.seen_rev;
        let session = self.session(client)?;
        let path = session.path().to_owned();
        session
            .reload()
            .map_err(|e| apply_failure(e, Some((&path, false))))?;
        let project = session.project().clone();
        let taken = session
            .taken_ids()
            .map_err(|e| apply_failure(e, Some((&path, false))))?;
        // Before probing, which can take a moment per file: nothing about the files changes these.
        if base.or(seen).is_none() {
            return Err(Failure::new("READ_FIRST", READ_FIRST));
        }
        adding::check(&project, &request, files.len()).map_err(Failure::bad_input)?;
        let mut probed = Vec::new();
        for file in &files {
            let file = self.media_in_dir(file)?;
            let info = tandemcut_media::probe_cached(&file)
                .map_err(|e| {
                    Failure::new(
                        "UNREADABLE_MEDIA",
                        format!("cannot read {}: {e}", file.display()),
                    )
                })?
                .info;
            probed.push(adding::Probed {
                file,
                kind: asset_kind(info.kind),
                duration: info.duration,
            });
        }
        let planned =
            adding::plan(&project, &path, &probed, &request, &taken).map_err(Failure::bad_input)?;
        let assets = planned.assets;
        let mut added = added_media(&planned.ops, &probed);
        // The reply names the assets and clips created, in order.
        let mut reply = self.apply(planned.ops, base, client)?;
        // The created IDs come in the order of the operations: each asset, then its clip.
        let created: Vec<String> = reply
            .data
            .get("created_ids")
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut clip_ids = created.iter().filter(|id| !assets.contains(id));
        let project = self.session(client)?.project();
        for entry in added.iter_mut().filter(|e| e.has_clip) {
            entry.clip = clip_ids.next().cloned();
            // The project is the one source of where a clip is (#161).
            entry.span = entry.clip.as_deref().and_then(|id| {
                let clip = project
                    .tracks
                    .iter()
                    .flat_map(|t| t.clips())
                    .find(|c| c.id == id)?;
                Some((clip.start, clip.end()?))
            });
        }
        // The lengths go right after the line that names what was created, before any warning,
        // so an agent can plan a cut without reading the project again (#151).
        let lines: Vec<String> = added.iter().map(AddedMedia::line).collect();
        let (head, rest) = match reply.text.split_once('\n') {
            Some((head, rest)) => (head.to_owned(), format!("\n{rest}")),
            None => (reply.text.clone(), String::new()),
        };
        reply.text = format!("{head}\n{}{rest}", lines.join("\n"));
        // Videos whose keyframes are far apart get a preview copy in the background, so the
        // picture tools are fast on them (#122).
        let files: Vec<PathBuf> = probed.into_iter().map(|p| p.file).collect();
        self.start_previews(&files);
        let added: Vec<Value> = added.iter().map(AddedMedia::data).collect();
        Ok(reply
            .with("assets", json!(assets))
            .with("added", json!(added)))
    }

    /// Starts `tandemcut transcribe` in the background as a job, in this connection's session
    /// and under its author, and returns once it is past its checks (or has ended), at most
    /// [`TRANSCRIBE_START_WAIT`] later.
    fn transcribe(&mut self, args: &Args, client: Option<&str>) -> Outcome {
        let base = args.base()?;
        let target = match (args.string("clip")?, args.string("track")?) {
            (Some(clip), None) => vec!["--clip".to_owned(), clip],
            (None, Some(track)) => vec!["--track".to_owned(), track, "--all".to_owned()],
            _ => {
                return Err(Failure::bad_input(
                    "give clip, to transcribe one clip, or track, for every clip with sound on it",
                ));
            }
        };
        let (project, _, _) = self.project_on_disk()?;
        self.check_assets(&project, &project_folder(&self.path()?)?)?;
        let Some(program) = self.program.clone() else {
            return Err(Failure::new(
                "UNAVAILABLE",
                "this server cannot run transcriptions: start it with `tandemcut mcp`",
            ));
        };
        let seen = self.seen_rev;
        let actor = self.actor.clone().unwrap_or_else(|| client_actor(client));
        let session = self.session(client)?;
        let path = std::path::absolute(session.path())
            .map_err(|e| Failure::new("ERROR", format!("cannot find the project file: {e}")))?;
        let session_id = session.id().to_owned();
        let Some(base) = base.or(seen) else {
            return Err(Failure::new("READ_FIRST", READ_FIRST));
        };
        let mut command = std::process::Command::new(program);
        command
            .arg("transcribe")
            .args(&target)
            .args([
                "--language",
                &args.string("language")?.unwrap_or("auto".into()),
            ])
            .args(["--model", &args.string("model")?.unwrap_or("small".into())]);
        if let Some(into) = args.string("into")? {
            command.args(["--into", &into]);
        }
        let jobs = TranscribeJobs::of(&path);
        let id = TranscribeJobs::new_id();
        command
            .args([
                "--job",
                &id,
                "--json",
                "--base",
                &base.to_string(),
                "--project",
            ])
            .arg(&path)
            .env("TANDEMCUT_ACTOR", actor.to_string())
            .env("TANDEMCUT_SESSION", session_id);
        let child = start_job(command, &jobs, &id)?;
        let job = started(&jobs, &id, child)?;
        let reply = job_reply(job)?;
        Ok(reply)
    }

    /// Where a transcribe job is.
    fn transcribe_status(&mut self, args: &Args) -> Outcome {
        let path = std::path::absolute(self.path()?)
            .map_err(|e| Failure::new("ERROR", format!("cannot find the project file: {e}")))?;
        let jobs = TranscribeJobs::of(&path);
        let job = match args.string("job")? {
            Some(id) => jobs
                .read(&id)
                .map_err(|e| Failure::new("NOT_FOUND", e.to_string()))?,
            None => jobs.list().pop().ok_or_else(|| {
                Failure::new(
                    "NOT_FOUND",
                    "this project has no transcribe jobs; start one with transcribe",
                )
            })?,
        };
        job_reply(job)
    }

    /// The folders whose media the agent may use, links resolved: the server's own and each
    /// `--allow-media` folder.
    fn media_roots(&self) -> Result<Vec<PathBuf>, Failure> {
        let dir = self
            .dir
            .canonicalize()
            .map_err(|e| Failure::new("ERROR", format!("cannot read the server's folder: {e}")))?;
        let mut roots = vec![dir];
        // A folder that has gone since the server started allows nothing.
        roots.extend(
            self.allow_media
                .iter()
                .filter_map(|d| d.canonicalize().ok()),
        );
        Ok(roots)
    }

    /// `given`, relative to `from` or absolute, with `.`, `..` and links resolved, when it is
    /// inside a folder of [`media_roots`](Self::media_roots). Every path to media the agent gives
    /// or the project names goes through here (#117). The answer for a path outside is
    /// `BAD_INPUT` whether or not the file exists, so it says nothing about the rest of the disk.
    fn fenced(&self, from: &Path, given: &str, named: &str) -> Result<PathBuf, Failure> {
        let roots = self.media_roots()?;
        // A path that cannot be resolved is refused as outside: its links cannot be checked.
        if let Some(path) = resolved(&from.join(given))
            && roots.iter().any(|root| path.starts_with(root))
        {
            return Ok(path);
        }
        Err(Failure::bad_input(format!(
            "{named} is not inside the folder the server runs in ({}) or a folder allowed with \
             --allow-media: the agent reaches no other files. A person can let it use another \
             folder by starting the server with `tandemcut mcp --allow-media <folder>`",
            self.dir.display()
        )))
    }

    /// Every asset of `project`, whose paths start at `folder`, is media the agent may use:
    /// checked before a tool reads media for a picture, a transcription or a render (#117).
    fn check_assets(&self, project: &Project, folder: &Path) -> Result<(), Failure> {
        for asset in &project.assets {
            self.fenced(
                folder,
                &asset.path,
                &format!("asset {} ({:?})", asset.id, asset.path),
            )?;
        }
        Ok(())
    }

    /// A media file the agent names for `add_media`: relative paths start at the server's
    /// folder, and the file must be inside it or an allowed folder.
    fn media_in_dir(&self, given: &str) -> Result<PathBuf, Failure> {
        let path = self.fenced(&self.dir, given, &format!("{given:?}"))?;
        // Whether the path is inside is settled before whether it exists (above), so the
        // answer for a path outside says nothing about the disk.
        if !path.exists() {
            return Err(Failure::new("NOT_FOUND", format!("{given} does not exist")));
        }
        if !path.is_file() {
            return Err(Failure::bad_input(format!("{given:?} is not a file")));
        }
        // Inside the server's folder, the folder as the person sees it, not resolved through
        // links, so the asset's path is relative to the project folder as they know it (a
        // temporary folder on macOS is a link).
        let dir = self.media_roots()?.swap_remove(0);
        Ok(match path.strip_prefix(&dir) {
            Ok(inside) => self.dir.join(inside),
            Err(_) => path,
        })
    }

    /// The project file as it is now, the folder its media paths start from, and which state it
    /// shows, in words. The picture tools read it as the render does, without the session:
    /// looking changes nothing.
    fn project_on_disk(&self) -> Result<(Project, PathBuf, String), Failure> {
        let path = self.path()?;
        let project = match tandemcut_core::read_file(&path) {
            Ok(project) => project,
            Err(LoadError::Io { source, .. }) => {
                return Err(Failure::new(
                    "ERROR",
                    format!("cannot read {}: {source}", file_name(&path)),
                ));
            }
            Err(e) => {
                return Err(issues_failure(
                    "INVALID",
                    "the project file has problems; fix them before looking at the edit:",
                    vec![e.to_issue()],
                ));
            }
        };
        let base = path.parent().unwrap_or(Path::new("")).to_owned();
        // A hand edit not logged yet is in the picture, but not in `rev`: say so, as `summary`
        // does, so the agent does not take the picture for that revision.
        let shown = match tandemcut_core::unlogged_edit(&path, &project) {
            Ok(Some(edit)) => format!("rev {} and a hand edit not logged yet", edit.since),
            _ => format!("rev {}", project.rev),
        };
        Ok((project, base, shown))
    }

    /// Starts the preview copies of `files` in the background, when this server has the
    /// `tandemcut` program to run (#122). Without a copy, the picture tools read the source.
    fn start_previews(&self, files: &[PathBuf]) {
        if let Some(program) = &self.program {
            tandemcut_media::start_previews(program, files);
        }
    }

    fn preview_frame(&mut self, args: &Args) -> Outcome {
        let at = args
            .number("time")?
            .ok_or_else(|| Failure::bad_input("time is required: seconds from the start"))?;
        if at < 0.0 {
            return Err(Failure::bad_input("time must be 0 or later"));
        }
        let width = args.picture_width()?;
        let (project, base, shown) = self.project_on_disk()?;
        self.check_assets(&project, &project_folder(&self.path()?)?)?;
        let size = size_for_width(&project, width);
        self.start_previews(&video_files(&project, &base));
        let frame = still(&project, &base, at, Some(size)).map_err(picture_failure)?;
        let jpeg = encode_jpeg(&frame.picture).map_err(picture_failure)?;
        let (w, h) = size;
        let text = format!(
            "Frame {} at {} ({shown}), {w}x{h}.{}",
            frame.frame,
            format_time(frame.time),
            warning_lines(&frame.warnings),
        );
        Ok(Reply::new(text)
            .with("warnings", json!(frame.warnings))
            .with("rev", json!(project.rev))
            .with("frame", json!(frame.frame))
            .with("time", json!(frame.time))
            .with("width", json!(w))
            .with("height", json!(h))
            .picture(jpeg))
    }

    fn contact_sheet(&mut self, args: &Args) -> Outcome {
        let count = args
            .whole("n", 1, u64::from(MOST_ON_A_SHEET))?
            .ok_or_else(|| {
                Failure::bad_input(format!(
                    "n is required: how many frames, 1 to {MOST_ON_A_SHEET}"
                ))
            })?;
        let width = args.picture_width()?;
        let (project, base, shown) = self.project_on_disk()?;
        self.check_assets(&project, &project_folder(&self.path()?)?)?;
        self.start_previews(&video_files(&project, &base));
        let sheet = contact_sheet(&project, &base, count, width).map_err(picture_failure)?;
        let jpeg = encode_jpeg(&sheet.picture).map_err(picture_failure)?;
        let (w, h) = (sheet.picture.width, sheet.picture.height);
        let times: Vec<String> = sheet.times.iter().map(|t| format_time(*t)).collect();
        let frames = match times.len() {
            1 => "1 frame".to_owned(),
            n => format!("{n} frames"),
        };
        let text = format!(
            "{frames} of {shown}, {} across and {} down, {w}x{h}. Times, left to right and top \
             to bottom: {}",
            sheet.columns,
            sheet.rows,
            times.join(", "),
        ) + &warning_lines(&sheet.warnings);
        Ok(Reply::new(text)
            .with("warnings", json!(sheet.warnings))
            .with("rev", json!(project.rev))
            .with("times", json!(sheet.times))
            .with("columns", json!(sheet.columns))
            .with("rows", json!(sheet.rows))
            .with("width", json!(w))
            .with("height", json!(h))
            .picture(jpeg))
    }

    fn history(&mut self, args: &Args, client: Option<&str>) -> Outcome {
        let by = args.actor_filter("by")?;
        let last = match args.0.get("last") {
            None | Some(Value::Null) => 20,
            Some(v) => v
                .as_u64()
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| Failure::bad_input("last must be a whole number from 1 to 100"))?
                as usize,
        };
        let session = self.session(client)?;
        let changes = history::read(session.path())
            .map_err(|e| Failure::new("ERROR", format!("cannot read the change log: {e}")))?;
        let mut shown: Vec<Change> = changes
            .into_iter()
            .filter(|c| by.as_ref().is_none_or(|f| f.matches(&c.by)))
            .collect();
        let skip = shown.len().saturating_sub(last);
        shown.drain(..skip);
        let mut lines = vec![format!(
            "This connection's session: {} (undo {{\"session\": \"this\"}} takes back all of it).",
            session.id()
        )];
        if shown.is_empty() {
            lines.push("No changes logged yet.".to_owned());
        }
        // Each run of changes from one session under its ID, so an agent that reads only the text
        // can pass it to undo {"session": …} (#142).
        let mut last_session: Option<&Option<String>> = None;
        for change in &shown {
            if last_session != Some(&change.session) {
                lines.push(match &change.session {
                    Some(id) => format!("Session {id}:"),
                    None => "No session:".to_owned(),
                });
                last_session = Some(&change.session);
            }
            lines.push(format!("  {}", change_line(change)));
        }
        let shown_json = json!(shown);
        let id = session.id().to_owned();
        self.read_history = true;
        Ok(Reply::new(lines.join("\n"))
            .with("session", json!(id))
            .with("changes", shown_json))
    }

    fn undo(&mut self, args: &Args, client: Option<&str>) -> Outcome {
        let by = args.actor_filter("by")?;
        let rev = match args.0.get("rev") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_u64()
                    .ok_or_else(|| Failure::bad_input("rev must be a revision number"))?,
            ),
        };
        let wanted = args.string("session")?;
        if [by.is_some(), rev.is_some(), wanted.is_some()]
            .iter()
            .filter(|&&given| given)
            .count()
            > 1
        {
            return Err(Failure::bad_input(
                "give at most one of by, rev and session",
            ));
        }
        self.read_first()?;
        let this = self.session(client)?.id().to_owned();
        let selector = match (rev, wanted, by) {
            (Some(rev), _, _) => Selector::Rev(rev),
            (_, Some(s), _) if s == "this" => Selector::Session(this),
            (_, Some(s), _) => Selector::Session(s),
            (_, _, Some(by)) => Selector::Last(Some(by)),
            // Plain undo takes back this connection's own newest change, never a newer one by
            // the person or another agent (#63).
            _ => Selector::LastInSession(this),
        };
        self.take_back(client, "Undid", |s| s.undo(selector))
    }

    fn take_back(
        &mut self,
        client: Option<&str>,
        verb: &str,
        run: impl FnOnce(&mut Session) -> Result<Applied, ApplyError>,
    ) -> Outcome {
        let seen = self.seen_rev;
        let session = self.session(client)?;
        let path = session.path().to_owned();
        let id = session.id().to_owned();
        // The session's view ends at its own last write, so every record after it that carries
        // this session's ID was written by this call; others' changes in between are left out.
        let before = session.project().rev;
        let applied = run(session).map_err(|e| match e {
            // The agent's own undo and redo records are not "theirs": undoing them would only
            // undo the agent's undo (#63).
            ApplyError::Conflict(mut c) => {
                let ours: Vec<String> = c
                    .theirs
                    .iter()
                    .filter(|r| r.session.as_deref() == Some(id.as_str()))
                    .map(|r| format!("#{}", r.rev))
                    .collect();
                c.theirs
                    .retain(|r| r.session.as_deref() != Some(id.as_str()));
                let only_ours = !ours.is_empty() && c.theirs.is_empty();
                let mut failure = conflict_failure(c, Some((&path, true)));
                if only_ours {
                    let (them, that) = if ours.len() == 1 {
                        ("change", "that one")
                    } else {
                        ("changes", "those")
                    };
                    failure.text = failure.text.replace(
                        UNDO_LATER_FIRST,
                        &format!(
                            "Nothing was changed. A later {them} made over this connection ({}) \
                             touched the same things; undo {that} first.",
                            ours.join(", ")
                        ),
                    );
                }
                failure
            }
            e => apply_failure(e, Some((&path, true))),
        })?;
        let log =
            tandemcut_core::log::read(&tandemcut_core::log::log_path(&path)).unwrap_or_default();
        let written: Vec<u64> = log
            .iter()
            .filter(|r| r.rev > before && r.session.as_deref() == Some(id.as_str()))
            .map(|r| r.rev)
            .collect();
        let taken: Vec<Change> = history::changes(&log)
            .into_iter()
            .filter(|c| written.contains(&c.rev))
            .collect();
        if let Some(seen) = seen {
            self.advance_seen(seen, applied.rev);
        }
        let mut lines = vec![format!("{verb} (rev {}):", applied.rev)];
        lines.extend(taken.iter().map(change_line));
        Ok(Reply::new(lines.join("\n"))
            .with("rev", json!(applied.rev))
            .with("changes", json!(taken)))
    }
}

/// A tool's arguments.
struct Args(Map<String, Value>);

impl Args {
    fn string(&self, key: &str) -> Result<Option<String>, Failure> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(Failure::bad_input(format!("{key} must be a string"))),
        }
    }

    fn base(&self) -> Result<Option<u64>, Failure> {
        match self.0.get("base") {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v.as_u64().map(Some).ok_or_else(|| {
                Failure::bad_input("base must be the revision number (rev) you read")
            }),
        }
    }

    fn number(&self, key: &str) -> Result<Option<f64>, Failure> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => {
                check_number(v, key)?;
                v.as_f64()
                    .map(Some)
                    .ok_or_else(|| Failure::bad_input(format!("{key} must be a number")))
            }
        }
    }

    /// A whole number from `least` to `most`, when given.
    fn whole(&self, key: &str, least: u64, most: u64) -> Result<Option<u32>, Failure> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .filter(|n| (least..=most).contains(n))
                .and_then(|n| u32::try_from(n).ok())
                .map(Some)
                .ok_or_else(|| {
                    Failure::bad_input(format!(
                        "{key} must be a whole number from {least} to {most}"
                    ))
                }),
        }
    }

    /// `width` of a picture tool: [`MAX_PICTURE_WIDTH`] when not given.
    fn picture_width(&self) -> Result<u32, Failure> {
        Ok(self
            .whole(
                "width",
                u64::from(MIN_PICTURE_WIDTH),
                u64::from(MAX_PICTURE_WIDTH),
            )?
            .unwrap_or(MAX_PICTURE_WIDTH))
    }

    fn actor_filter(&self, key: &str) -> Result<Option<ActorFilter>, Failure> {
        self.string(key)?
            .map(|s| s.parse().map_err(Failure::bad_input))
            .transpose()
    }
}

/// An edit tool's arguments as an operation, and the `base` given with it.
fn parse_op(name: &str, mut args: Map<String, Value>) -> Result<(Op, Option<u64>), Failure> {
    let base = Args(args.clone()).base()?;
    args.remove("base");
    if name == "set_settings"
        && let Some(preset) = args.remove("preset").filter(|v| !v.is_null())
    {
        // A size by name, as `new_project` and `tandemcut settings --preset` take it (#149).
        if args.contains_key("width") || args.contains_key("height") {
            return Err(Failure::bad_input(
                "give either preset or width and height, not both",
            ));
        }
        let Value::String(preset) = preset else {
            return Err(Failure::bad_input("preset must be a string"));
        };
        let (width, height) = size_preset(&preset)?.size();
        args.insert("width".into(), json!(width));
        args.insert("height".into(), json!(height));
    }
    if args.contains_key("prune") {
        return Err(Failure::bad_input("prune is not an argument of this tool"));
    }
    let mut value = Value::Object(args);
    check_numbers(&value, "")?;
    normalize_numbers(&mut value);
    let op =
        Op::from_parts(name, &value).map_err(|e| Failure::bad_input(format!("{name}: {e}")))?;
    Ok((op, base))
}

/// The output size preset with this name, or a bad input that lists the names.
fn size_preset(name: &str) -> Result<Preset, Failure> {
    Preset::from_name(name).ok_or_else(|| {
        Failure::bad_input(format!(
            "unknown preset {name:?}; use {}",
            Preset::NAMES.join(", ")
        ))
    })
}

/// Checks the number fields of an object of arguments (see [`NUMBER_FIELDS`]) and of the known
/// objects in it, before they reach an operation whose message would repeat a huge number as
/// hundreds of digits or name no field (#63). Unknown fields are not looked at.
fn check_numbers(value: &Value, at: &str) -> Result<(), Failure> {
    let Value::Object(map) = value else {
        return Ok(());
    };
    for (key, v) in map {
        let here = if at.is_empty() {
            key.clone()
        } else {
            format!("{at}.{key}")
        };
        if NUMBER_FIELDS.contains(&key.as_str()) {
            check_number(v, &here)?;
        } else if OBJECT_FIELDS.contains(&key.as_str()) {
            match v {
                Value::Array(items) => {
                    for (i, item) in items.iter().enumerate() {
                        check_numbers(item, &format!("{here}[{i}]"))?;
                    }
                }
                v => check_numbers(v, &here)?,
            }
        }
    }
    Ok(())
}

/// Refuses a number field that holds something other than a number, or a number beyond
/// [`MAX_ARG_NUMBER`], written short. `null` passes: it removes the field.
fn check_number(value: &Value, at: &str) -> Result<(), Failure> {
    match value {
        Value::Null => Ok(()),
        Value::Number(n) => match n.as_f64() {
            Some(x) if x.is_finite() && x.abs() <= MAX_ARG_NUMBER => Ok(()),
            Some(x) if x.is_finite() => Err(Failure::bad_input(format!(
                "{at} is {x:e}, out of range: numbers must be between -{MAX_ARG_NUMBER:e} and \
                 {MAX_ARG_NUMBER:e}"
            ))),
            _ => Err(Failure::bad_input(format!("{at} must be a finite number"))),
        },
        // JSON has no infinity or NaN, so a client sends them as text.
        Value::String(text) => Err(Failure::bad_input(format!(
            "{at} must be a number, got the text {text:?}"
        ))),
        Value::Bool(b) => Err(Failure::bad_input(format!(
            "{at} must be a number, got {b}"
        ))),
        Value::Array(_) | Value::Object(_) => Err(Failure::bad_input(format!(
            "{at} must be a number, got a {}",
            if value.is_array() { "list" } else { "object" }
        ))),
    }
}

/// The author for a client that did not set one: `agent:<its name>`, in the characters the log
/// allows.
fn client_actor(client: Option<&str>) -> Actor {
    let name: String = client
        .unwrap_or_default()
        .trim()
        .chars()
        .filter_map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                Some(c)
            } else if c.is_whitespace() {
                Some('-')
            } else {
                None
            }
        })
        .collect();
    Actor::Agent(if name.is_empty() {
        "mcp".to_owned()
    } else {
        name
    })
}

/// The folder a project's asset paths start at: the project file's own, as an absolute path.
fn project_folder(project_file: &Path) -> Result<PathBuf, Failure> {
    let file = std::path::absolute(project_file)
        .map_err(|e| Failure::new("ERROR", format!("cannot find the project file: {e}")))?;
    Ok(file.parent().unwrap_or(Path::new("/")).to_owned())
}

/// The assets that `ops` add, batches included.
fn added_assets(ops: &[Op]) -> Vec<&Map<String, Value>> {
    let mut out = Vec::new();
    for op in ops {
        match op {
            Op::AddAsset { asset, .. } => out.push(asset),
            Op::Batch { ops } => out.extend(added_assets(ops)),
            _ => {}
        }
    }
    out
}

/// How many new IDs a done transcription lists.
const CREATED_IDS_SHOWN: usize = 10;

/// How long `transcribe` waits for its job to get past its checks: long enough that a wrong clip
/// or language comes back as the tool's own error.
const TRANSCRIBE_START_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Starts job `id`'s process: its output goes to the job's `.transcribe.out`, it runs in a
/// process group of its own, and a thread waits for it so it leaves no zombie behind.
fn start_job(
    mut command: std::process::Command,
    jobs: &TranscribeJobs,
    id: &str,
) -> Result<std::process::Child, Failure> {
    let cannot =
        |e: std::io::Error| Failure::new("ERROR", format!("cannot start the transcription: {e}"));
    std::fs::create_dir_all(jobs.dir()).map_err(cannot)?;
    let output = std::fs::File::create(jobs.output(id)).map_err(cannot)?;
    command
        .stdin(std::process::Stdio::null())
        .stdout(output)
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command.spawn().map_err(cannot)
}

/// Waits up to [`TRANSCRIBE_START_WAIT`] for job `id` to get past its checks or end, and returns
/// its record as it stands then. The process is waited for on a thread of its own: it outlives
/// this call.
fn started(
    jobs: &TranscribeJobs,
    id: &str,
    mut child: std::process::Child,
) -> Result<TranscribeJob, Failure> {
    let deadline = std::time::Instant::now() + TRANSCRIBE_START_WAIT;
    let job = loop {
        let exited = child.try_wait().ok().flatten();
        if let Ok(job) = jobs.read(id)
            && (job.ended() || job.step != transcribe_job::CHECKING || exited.is_some())
        {
            break job;
        }
        if let Some(status) = exited {
            // It ended before it wrote a record: its result, if it printed one, says why.
            let printed = std::fs::read_to_string(jobs.output(id))
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let _ = std::fs::remove_file(jobs.output(id));
            return Err(match printed {
                Some(outcome) => outcome_failure(id, &outcome),
                None => Failure::new(
                    "ERROR",
                    format!("the transcription stopped before it started ({status})"),
                ),
            });
        }
        if std::time::Instant::now() >= deadline {
            // Slow to start: it writes its record as soon as it runs.
            break jobs.read(id).unwrap_or_else(|_| {
                let mut job = TranscribeJob::started(id, Path::new(""));
                job.pid = child.id();
                job
            });
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(job)
}

/// The reply for a transcribe job: where it is while it runs, its result when done, and a tool
/// error when it failed.
fn job_reply(job: TranscribeJob) -> Outcome {
    let id = job.id.clone();
    match job.state {
        transcribe_job::State::Running => {
            let percent = job
                .percent
                .map(|p| format!(", {p:.0}%"))
                .unwrap_or_default();
            Ok(Reply::new(format!(
                "Transcribe job {id} is running: {}{percent}. Follow it with transcribe_status \
                 {{\"job\": \"{id}\"}}; it takes minutes, more the first time, while the models \
                 download.",
                job.step
            ))
            .with("job", json!(id))
            .with("state", json!("running"))
            .with("step", json!(job.step))
            .with("percent", json!(job.percent)))
        }
        transcribe_job::State::Done => {
            let outcome = job.outcome.unwrap_or_default();
            let rev = outcome["rev"].as_u64().unwrap_or_default();
            let summary = outcome["summary"].as_str().unwrap_or("Transcribed");
            let mut reply = Reply::new(format!(
                "Job {id} is done. {summary} (rev {rev}). Read the project again before your next \
                 edit."
            ))
            .with("job", json!(id))
            .with("state", json!("done"));
            for key in ["rev", "changed", "summary", "warnings"] {
                if let Some(value) = outcome.get(key) {
                    reply = reply.with(key, value.clone());
                }
            }
            // A long clip makes hundreds of captions: give the count and the first few, and
            // leave the rest to `get_project`, so the reply stays small (#26).
            if let Some(Value::Array(ids)) = outcome.get("created_ids") {
                if ids.len() > CREATED_IDS_SHOWN {
                    reply.text.push_str(&format!(
                        " It created {} items; created_ids holds the first {CREATED_IDS_SHOWN}, \
                         and get_project shows the rest.",
                        ids.len()
                    ));
                }
                reply = reply.with("created_count", json!(ids.len())).with(
                    "created_ids",
                    json!(&ids[..ids.len().min(CREATED_IDS_SHOWN)]),
                );
            }
            Ok(reply)
        }
        transcribe_job::State::Failed => {
            Err(outcome_failure(&id, &job.outcome.unwrap_or_default()))
        }
    }
}

/// The tool error for job `id` that failed with `outcome`, the command's `--json` result: its
/// error as it is, with the job's ID added.
fn outcome_failure(id: &str, outcome: &Value) -> Failure {
    let mut error = match &outcome["error"] {
        Value::Object(error) => error.clone(),
        _ => Map::from_iter([
            ("code".to_owned(), json!("ERROR")),
            ("message".to_owned(), json!("the transcription failed")),
        ]),
    };
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("the transcription failed")
        .to_owned();
    error.insert("job".to_owned(), json!(id));
    Failure {
        text: format!("Transcribe job {id} failed, and nothing was changed: {message}"),
        error: Value::Object(error),
    }
}

/// `path` with `.`, `..` and links resolved, one name at a time from the start: each part that
/// exists is resolved on disk, through links, and `..` steps back from what the path reached so
/// far. So `missing/../link/x` follows `link` wherever it points, as the agent's later reads would
/// (#117). `None` when a part cannot be resolved for any reason but not existing (a dangling link,
/// a link loop, a name past the system's path length, a file in the middle of the path): only a
/// part that is truly missing goes on by its name alone.
pub(crate) fn resolved(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
                continue;
            }
            Component::CurDir => continue,
            Component::Normal(_) | Component::RootDir | Component::Prefix(_) => out.push(part),
        }
        match out.canonicalize() {
            Ok(real) => out = real,
            // Only a name that is truly missing goes on by its name. A name too long to look up,
            // a loop, a folder that cannot be read or a file in the middle of the path cannot be
            // checked, so they count as unresolved.
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && matches!(out.symlink_metadata(),
                        Err(m) if m.kind() == std::io::ErrorKind::NotFound) => {}
            Err(_) => return None,
        }
    }
    Some(out)
}

fn asset_kind(kind: tandemcut_media::Kind) -> AssetKind {
    match kind {
        tandemcut_media::Kind::Video => AssetKind::Video,
        tandemcut_media::Kind::Audio => AssetKind::Audio,
        tandemcut_media::Kind::Image => AssetKind::Image,
        tandemcut_media::Kind::Font => AssetKind::Font,
    }
}

/// `warnings` (damaged sources a picture or a render read from, #106) as lines after a reply's
/// text.
fn warning_lines(warnings: &[String]) -> String {
    warnings
        .iter()
        .map(|w| format!("\nWarning: {w}."))
        .collect()
}

/// A picture that could not be made: a time past the end, a media file that is missing or
/// unreadable.
fn picture_failure(e: tandemcut_media::Error) -> Failure {
    Failure::new("PICTURE_FAILED", e.to_string())
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |f| f.to_string_lossy().into_owned(),
    )
}

/// `#18 12:04 agent:claude-code trimmed c_12 (out 10.2 → 9.4)`
fn change_line(c: &Change) -> String {
    let time = c.at.get(11..16).unwrap_or(&c.at);
    let undone = if c.undone { "  (undone)" } else { "" };
    format!("#{} {time} {} {}{undone}", c.rev, c.by, c.summary)
}

/// One track, clip, caption, asset or marker by ID, as `{"<kind>": item}`, with `"track"` for
/// clips and captions.
fn find_item(project: &Project, id: &str) -> Option<Map<String, Value>> {
    let one = |kind: &str, item: Value, track: Option<&str>| {
        let mut out = Map::new();
        if let Some(track) = track {
            out.insert("track".into(), json!(track));
        }
        out.insert(kind.to_owned(), item);
        Some(out)
    };
    for track in &project.tracks {
        if track.id == id {
            return one("track", json!(track), None);
        }
        if let Some(clip) = track.clips.iter().flatten().find(|c| c.id == id) {
            return one("clip", json!(clip), Some(&track.id));
        }
        if let Some(caption) = track.captions.iter().flatten().find(|c| c.id == id) {
            return one("caption", json!(caption), Some(&track.id));
        }
    }
    if let Some(asset) = project.assets.iter().find(|a| a.id == id) {
        return one("asset", json!(asset), None);
    }
    if let Some(marker) = project.markers.iter().flatten().find(|m| m.id == id) {
        return one("marker", json!(marker), None);
    }
    None
}

/// What a failed edit, undo or read tells the agent. `log` is the project and whether this was
/// an undo or redo, for conflicts.
fn apply_failure(e: ApplyError, log: Option<(&Path, bool)>) -> Failure {
    match e {
        ApplyError::Conflict(c) => conflict_failure(c, log),
        ApplyError::Rejected {
            op_index,
            op,
            error,
        } => {
            let mut text = error.message.clone();
            if error.code == "TRACK_LOCKED" {
                text.push_str(" The person locked it; ask them before unlocking it.");
            }
            Failure {
                text,
                error: json!({
                    "code": error.code,
                    "message": error.message,
                    "op_index": op_index,
                    "op": op,
                }),
            }
        }
        ApplyError::Invalid(issues) => issues_failure(
            "INVALID",
            "the change would make the project invalid; nothing was changed:",
            issues,
        ),
        ApplyError::EditedInvalid(issues) => issues_failure(
            "EDITED_INVALID",
            "the file was edited directly and is now invalid; nothing was changed until it is \
             fixed:",
            issues,
        ),
        e @ ApplyError::BaseUnavailable { .. } => Failure::new(
            "BASE_UNAVAILABLE",
            format!("{e}. Call summary or get_project and pass the rev it shows as base."),
        ),
        ApplyError::NothingToUndo(message) => Failure::new("NOTHING_TO_UNDO", message),
        e @ ApplyError::LockTimeout => Failure::new("LOCK_TIMEOUT", format!("{e}; try again")),
        e => Failure::new("ERROR", e.to_string()),
    }
}

fn issues_failure(code: &str, first: &str, issues: Vec<Issue>) -> Failure {
    let mut lines = vec![first.to_owned()];
    lines.extend(issues.iter().map(|i| format!("  {i}")));
    Failure {
        text: lines.join("\n"),
        error: json!({"code": code, "message": first.trim_end_matches(':'), "issues": issues}),
    }
}

fn conflict_failure(c: Conflict, log: Option<(&Path, bool)>) -> Failure {
    let undo = log.is_some_and(|(_, undo)| undo);
    // The other side's changes in plain words, read from the whole log so undo records name
    // what they undid.
    let theirs_revs: Vec<u64> = c.theirs.iter().map(|r| r.rev).collect();
    let all = log
        .and_then(|(path, _)| history::read(path).ok())
        .unwrap_or_else(|| history::changes(&c.theirs));
    let theirs: Vec<Change> = all
        .into_iter()
        .filter(|ch| theirs_revs.contains(&ch.rev))
        .collect();
    let message = ApplyError::Conflict(c.clone()).to_string();
    let stale_save = c.op == tandemcut_core::log::EXTERNAL_EDIT;
    // Saved at a revision the log cannot rebuild: what the person changed is unknown.
    let unknown_base = stale_save && matches!(c.mismatches.as_slice(), [m] if m.path == "rev");
    // Saved from an older revision found by its `head`, with `rev` raised by hand (#72).
    let rev_raised = stale_save && matches!(c.mismatches.as_slice(), [m] if m.path == "head");
    let mut lines = vec![if rev_raised {
        format!(
            "CONFLICT: the person's file was opened at revision {}, but its rev says {}, and \
             the project changed since.",
            shown(&c.mismatches[0].expected),
            shown(&c.mismatches[0].found)
        )
    } else if unknown_base {
        format!(
            "CONFLICT: the person saved the file from revision {}, which the log cannot rebuild, \
             and the project changed since.",
            shown(&c.mismatches[0].expected)
        )
    } else if stale_save {
        "CONFLICT: the person saved the file from an older revision, and their hand edit changes \
         what was changed since."
            .to_owned()
    } else if c.external_edit {
        "CONFLICT: the file was edited directly since your revision, so what you read cannot be \
         checked against it."
            .to_owned()
    } else if undo {
        "CONFLICT: a later change touched the same things.".to_owned()
    } else {
        "CONFLICT: what this edit touches changed since your revision.".to_owned()
    }];
    for m in c.mismatches.iter().filter(|_| !unknown_base && !rev_raised) {
        lines.push(format!(
            "  {}: {} {}, the file now has {}",
            m.path,
            if stale_save {
                "their copy had"
            } else if undo {
                "undo expects"
            } else {
                "you read"
            },
            shown(&m.expected),
            shown(&m.found)
        ));
    }
    for ch in &theirs {
        lines.push(format!("  changed by {}", change_line(ch)));
    }
    let last_missing = log.is_some_and(|(path, _)| !tandemcut_core::log::last_path(path).is_file());
    lines.push(if rev_raised {
        format!(
            "Nothing was changed. No copy of the newest version exists next to the file, so the \
             changes above are only in the log. Tell the person to take their hand edit back and \
             set \"rev\" to {} again, then save; the next call then adds those changes to it. \
             Then they make their edit again.",
            shown(&c.mismatches[0].expected)
        )
    } else if stale_save && last_missing {
        format!(
            "Nothing was changed. No copy of the newest version exists next to the file, so the \
             changes above are only in the log. Tell the person to take their hand edit back and \
             save, so the file is revision {} again; the next call then adds those changes to it. \
             Then they make their edit again.",
            c.mismatches
                .first()
                .map_or_else(|| "?".to_owned(), |m| shown(&m.expected))
        )
    } else if stale_save {
        let copy = log
            .and_then(|(path, _)| {
                tandemcut_core::log::last_path(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .map_or_else(
                || "in a hidden file ending in .last".to_owned(),
                |name| format!("as {name}"),
            );
        format!(
            "Nothing was changed. Their hand edit was not logged; tell the person to reload the \
             file and make it again. The newest version is kept next to the file {copy}."
        )
    } else if undo && !c.external_edit {
        let revs: Vec<String> = theirs.iter().map(|ch| format!("#{}", ch.rev)).collect();
        if revs.is_empty() {
            UNDO_LATER_FIRST.to_owned()
        } else {
            format!(
                "Nothing was changed. Undo {} first, or keep both.",
                revs.join(", ")
            )
        }
    } else {
        "Nothing was changed. Read the project again (summary or get_project), decide again \
         with their change in mind, and pass the new rev as base."
            .to_owned()
    });
    Failure {
        text: lines.join("\n"),
        error: json!({
            "code": "CONFLICT",
            "message": message,
            "op_index": c.op_index,
            "op": c.op,
            "mismatches": c.mismatches,
            "external_edit": c.external_edit,
            "theirs": theirs,
        }),
    }
}

fn shown(v: &Value) -> String {
    if v.is_null() {
        "nothing".to_owned()
    } else {
        v.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::resolved;
    use std::fs;
    use std::path::PathBuf;

    /// An empty folder of the system's temporary folder, resolved through links.
    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-mcp-unit-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn resolves_dots_through_parts_that_do_not_exist() {
        let dir = scratch("dots");
        fs::create_dir(dir.join("media")).unwrap();
        assert_eq!(
            resolved(&dir.join("media/gone/../clip.mp4")),
            Some(dir.join("media/clip.mp4"))
        );
        assert_eq!(
            resolved(&dir.join("media/gone/../../../x.mp4")),
            Some(dir.parent().unwrap().join("x.mp4"))
        );
        assert_eq!(resolved(&dir.join("./media/.")), Some(dir.join("media")));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn resolves_a_link_to_where_it_points() {
        let dir = scratch("link");
        let outside = scratch("link-target");
        std::os::unix::fs::symlink(&outside, dir.join("away")).unwrap();
        assert_eq!(
            resolved(&dir.join("away/none.mp4")),
            Some(outside.join("none.mp4"))
        );
        // A part that exists but cannot be resolved: a dangling link, a loop, a path too long.
        std::os::unix::fs::symlink(dir.join("gone"), dir.join("dangling")).unwrap();
        std::os::unix::fs::symlink(dir.join("loop"), dir.join("loop")).unwrap();
        assert_eq!(resolved(&dir.join("dangling/x.mp4")), None);
        assert_eq!(resolved(&dir.join("loop/x.mp4")), None);
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }

    /// The reviewer's case on #119: folders so deep that resolving the path fails with a name too
    /// long, while the short path through a link still opens. The link must not be trusted. Linux
    /// only: macOS limits the path a link expands to as well, so it cannot build this tree; the
    /// test below covers the same hole there.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_link_too_deep_to_resolve_is_not_trusted() {
        let dir = scratch("deep");
        let outside = scratch("deep-target");
        // Each level is made through a link to the one before, so no path given to the system is
        // long; the whole is past Linux's PATH_MAX (4096).
        let mut through = PathBuf::from(".");
        for level in 0..18 {
            let name = char::from(b'a' + level).to_string().repeat(240);
            fs::create_dir(dir.join(&through).join(&name)).unwrap();
            let link = format!("j{level}");
            std::os::unix::fs::symlink(through.join(&name), dir.join(&link)).unwrap();
            through = PathBuf::from(link);
        }
        std::os::unix::fs::symlink(&outside, dir.join(&through).join("linkout")).unwrap();
        std::os::unix::fs::symlink(&through, dir.join("s")).unwrap();
        assert!(dir.join("s/linkout").exists(), "the short path opens");
        assert!(
            dir.join("s/linkout").canonicalize().is_err(),
            "this system resolves the whole path, so it tests nothing"
        );
        assert_eq!(resolved(&dir.join("s/linkout/secret.mp4")), None);
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }

    /// The reviewer's exact shape on #119: the link to the deep folder resolves, to a path just
    /// under the system's limit, and only the next name, a link outside, crosses it. Looking that
    /// name up fails with a name too long, not with "not found", so it must not be trusted.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_link_whose_name_crosses_the_path_limit_is_not_trusted() {
        const PATH_MAX: usize = if cfg!(target_os = "macos") {
            1024
        } else {
            4096
        };
        let dir = scratch("limit");
        let outside = scratch("limit-target");
        // The deep folder's whole path: short enough to resolve, too short to add "/linkout".
        let wanted = PATH_MAX - 4;
        let mut left = wanted - dir.as_os_str().len();
        let mut deep = PathBuf::new();
        let mut letter = b'a';
        while left > 0 {
            let mut step = left.min(241);
            if left - step == 1 {
                step -= 1;
            }
            deep.push(char::from(letter).to_string().repeat(step - 1));
            letter += 1;
            left -= step;
        }
        fs::create_dir_all(dir.join(&deep)).unwrap();
        assert_eq!(dir.join(&deep).as_os_str().len(), wanted);
        std::os::unix::fs::symlink(&deep, dir.join("s")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("s/linkout")).unwrap();
        assert!(dir.join("s").canonicalize().is_ok(), "s must resolve");
        assert!(dir.join("s/linkout").exists(), "the short path opens");
        assert_eq!(resolved(&dir.join("s/linkout/secret.mp4")), None);
        // A file in the middle of a path cannot be opened either.
        fs::write(dir.join("file"), "").unwrap();
        assert_eq!(resolved(&dir.join("file/x.mp4")), None);
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }
}
