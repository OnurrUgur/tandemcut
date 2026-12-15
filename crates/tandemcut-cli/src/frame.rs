//! `tandemcut frame`: one frame of the edit, or a contact sheet of frames across it, as a JPEG,
//! without a render (#18). An agent looks at it to check what an edit did.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{ArgGroup, Args};
use serde_json::{Value, json};
use tandemcut_core::time::format_time;
use tandemcut_render::{MOST_ON_A_SHEET, contact_sheet, size_for_width, still, write_jpeg};

use crate::edit::{Failure, print_json, time_arg};

/// Width of a single frame when none is given.
const FRAME_WIDTH: u32 = 960;
/// Width of a contact sheet when none is given.
const SHEET_WIDTH: u32 = 1920;

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("what").required(true).args(["at", "sheet"])))]
pub struct FrameArgs {
    /// The time of the frame, as 62.5, 1:02.5 or 1:01:02.5: the frame of the timeline it falls
    /// on.
    #[arg(long, value_parser = time_arg)]
    pub at: Option<f64>,
    /// A contact sheet of N frames (1 to 100) spread evenly across the edit, each labelled with
    /// its time.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=i64::from(MOST_ON_A_SHEET)))]
    pub sheet: Option<u32>,
    /// Width in pixels; the height keeps the project's shape. Default: 960 for a frame, 1920 for
    /// a sheet.
    #[arg(long, value_parser = clap::value_parser!(u32).range(16..=8192))]
    pub width: Option<u32>,
    /// The JPEG file to write; an existing one is replaced.
    #[arg(short, long, value_name = "FILE")]
    pub output: PathBuf,
    /// The project file. Default: the only *.tandem.json in the current folder.
    #[arg(long, value_name = "FILE")]
    pub project: Option<PathBuf>,
    /// Print what was written as JSON.
    #[arg(long)]
    pub json: bool,
}

pub fn frame(args: FrameArgs, find: impl Fn() -> Result<PathBuf>) -> ExitCode {
    let json = args.json;
    match write(args, find) {
        Ok((text, value)) => {
            if json {
                print_json(&value);
            } else {
                for warning in value["warnings"].as_array().into_iter().flatten() {
                    eprintln!("warning: {}", warning.as_str().unwrap_or_default());
                }
                print!("{text}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => Failure::input(e).report(json),
    }
}

/// Writes the JPEG; returns what to print, as text and as JSON.
fn write(args: FrameArgs, find: impl Fn() -> Result<PathBuf>) -> Result<(String, Value)> {
    let path = args.project.map_or_else(find, Ok)?;
    let project = tandemcut_core::read_file(&path).map_err(|e| match e {
        tandemcut_core::LoadError::Io { source, .. } => {
            anyhow::Error::new(source).context(format!("cannot read {}", path.display()))
        }
        e => anyhow::anyhow!("{}", e.to_issue()),
    })?;
    let base = path.parent().unwrap_or(Path::new(""));
    // A video with no copy yet gets one in the background for the next frame (#122); this
    // frame reads the source.
    crate::start_previews(&tandemcut_render::video_files(&project, base));
    let output = &args.output;
    let jpeg = output
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"));
    if !jpeg {
        bail!(
            "{} does not end in .jpg: the frame is written as a JPEG",
            output.display()
        );
    }
    let shown = output.display();
    if let Some(count) = args.sheet {
        let width = args.width.unwrap_or(SHEET_WIDTH);
        let sheet = contact_sheet(&project, base, count, width)?;
        write_jpeg(&project, base, &sheet.picture, output)?;
        let (w, h) = (sheet.picture.width, sheet.picture.height);
        let times: Vec<String> = sheet.times.iter().map(|t| format_time(*t)).collect();
        let text = format!(
            "Wrote {shown}: {} frames, {} across and {} down, {w}x{h}.\nTimes, left to right and top to bottom: {}\n",
            times.len(),
            sheet.columns,
            sheet.rows,
            times.join(", ")
        );
        let value = json!({
            "output": shown.to_string(),
            "width": w,
            "height": h,
            "columns": sheet.columns,
            "rows": sheet.rows,
            "times": sheet.times,
        });
        return Ok((text, with_warnings(value, sheet.warnings)));
    }
    let at = args.at.context("give --at or --sheet")?;
    let size = size_for_width(&project, args.width.unwrap_or(FRAME_WIDTH));
    let frame = still(&project, base, at, Some(size))?;
    write_jpeg(&project, base, &frame.picture, output)?;
    let (w, h) = size;
    let text = format!(
        "Wrote {shown}: frame {} at {}, {w}x{h}.\n",
        frame.frame,
        format_time(frame.time)
    );
    let value = json!({
        "output": shown.to_string(),
        "width": w,
        "height": h,
        "frame": frame.frame,
        "time": frame.time,
    });
    Ok((text, with_warnings(value, frame.warnings)))
}

/// `value` with `warnings`, the damaged sources the picture was read from (#106), when there are
/// any.
fn with_warnings(mut value: Value, warnings: Vec<String>) -> Value {
    if !warnings.is_empty() {
        value["warnings"] = json!(warnings);
    }
    value
}
