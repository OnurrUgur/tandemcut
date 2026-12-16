# Working on TandemCut (for AI agents and people)

TandemCut is a video editor where a person on a timeline and an AI agent edit the same JSON project
file. Read the README first, then the docs linked at the end of this file.

## Build and test

macOS first. FFmpeg 9.1 comes from Homebrew for development:

```sh
brew install ffmpeg pkg-config cmake libass        # once; Homebrew's FFmpeg is GPL: fine to develop with, never shipped; cmake builds whisper.cpp; libass draws subtitles
cargo build                                        # all crates; the toolchain is pinned in rust-toolchain.toml
cargo test                                         # all tests
cargo test --release -p tandemcut-core --test sequences -- --ignored  # 1,000 generated edit sequences, after changing the session or the operations: minutes with --release, far longer without
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo deny check                                   # licenses and sources (install: cargo install --locked cargo-deny)
cargo run -p tandemcut-cli -- --help               # the `tandemcut` binary
```

CI runs the same commands; the macOS job must be green before a merge.

Releases ship an LGPL-only FFmpeg built by `scripts/build-ffmpeg-lgpl.sh` (see
[THIRD_PARTY/ffmpeg/BUILD.md](THIRD_PARTY/ffmpeg/BUILD.md)). Never add `--enable-gpl`, libx264,
libx265 or OpenH264.

## Crates

| Crate | What belongs there |
|---|---|
| `tandemcut-core` | Project model, validation, edit operations, change log, file lock |
| `tandemcut-media` | FFmpeg wrapper: probe, decode, encode |
| `tandemcut-render` | Render pipeline (CPU reference, then wgpu) and audio mixer |
| `tandemcut-ass` | libass bindings |
| `tandemcut-whisper` | whisper.cpp wrapper and model download |
| `tandemcut-mcp` | MCP server (library, started by `tandemcut mcp`) |
| `tandemcut-cli` | The `tandemcut` binary |
| `tandemcut-app` | The GPUI desktop app |

`spikes/` holds throwaway experiments (not workspace members); `bench/` holds benchmark scripts.

## Rules

- **Every project change goes through `tandemcut-core` operations.** The CLI, MCP server and app are
  thin wrappers. Never write the project JSON from another crate.
- **Keep unknown JSON fields.** A tool writes back fields it does not understand, unchanged.
- **Licenses:** no GPL, AGPL or LGPL Rust dependencies. LGPL is allowed only for dynamically linked C
  libraries (FFmpeg, FriBidi). `cargo deny check` enforces this.
- **Never copy code from AGPL projects such as Cap or OpenChatCut.** Reading their design is fine.
- **Small pull requests with tests**, one topic each, branched from `main`. Explain what you checked.
- Record every important technical choice, with its reason, in `docs/decisions.md`. Ask the
  maintainer before a big one.

## Editing a project as an agent

- Sign your changes: `export TANDEMCUT_ACTOR=agent:<your name>`. Unsigned changes are logged as
  `cli`, which `--by agent` and `--by human` both leave out.
- Group your work: `export TANDEMCUT_SESSION=<an ID per task>`. Every command then logs into that
  session, and `tandemcut undo --session <ID>` takes the whole task back in one step. The ID is
  used as given (1 to 64 characters, no spaces), so pick a name of your own, such as
  `claude-trim-intro`: an ID another editor already logs under (the app's, or an MCP
  connection's) joins its session, and an undo by session then takes back both.
- Editing the JSON with your own file tools is fine: the next command logs it as a direct edit by
  `external` and builds on it. Run `tandemcut validate` afterwards.
- The author name is not authenticated. Any program on the computer can write `human:app` or
  `agent:<name>`, as it can change any file on disk; the log says who claimed a change, not who
  proved it.

## Docs

- [docs/agent-guide.md](docs/agent-guide.md): the workflow and rules for an agent cutting a video
  (also a Claude Code skill: [skills/tandemcut/SKILL.md](skills/tandemcut/SKILL.md))
- [docs/decisions.md](docs/decisions.md): technical decisions and why (wins over the other docs)
- [docs/project-format.md](docs/project-format.md): the project file format
- [docs/cli.md](docs/cli.md): every `tandemcut` command and option, made from `--help`; after
  changing a command or its help, run `cargo run -q -p tandemcut-cli -- help-markdown > docs/cli.md`
- [docs/v1-plan.md](docs/v1-plan.md): the 12-week plan and milestones
