//! The `tandemcut` command line. Every command reads and writes the project file through
//! `tandemcut-core`, so any agent that can run a shell can edit a project.

use clap::Parser;

// Shared by the edit commands (issue #14); only tested until then.
#[allow(dead_code)]
mod time;

/// TandemCut: a video editor where you and your AI agent edit the same project.
#[derive(Debug, Parser)]
#[command(name = "tandemcut", version, about, long_about = None)]
struct Cli {}

fn main() {
    let _cli = Cli::parse();
}
