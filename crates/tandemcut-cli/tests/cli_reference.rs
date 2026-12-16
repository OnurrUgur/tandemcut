//! `docs/cli.md` is what `tandemcut help-markdown` prints, so the reference never drifts from
//! `--help` (#127).

use std::process::Command;

fn help_markdown() -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .arg("help-markdown")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn docs_cli_md_is_the_current_help() {
    let page = help_markdown();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/cli.md");
    let committed = std::fs::read_to_string(path).unwrap_or_default();
    let first = page
        .lines()
        .zip(committed.lines())
        .position(|(now, then)| now != then)
        .unwrap_or_else(|| page.lines().count().min(committed.lines().count()));
    assert!(
        committed == page,
        "docs/cli.md is not what the command line says now, from line {}: run \
         `tandemcut help-markdown > docs/cli.md` \
         (cargo run -q -p tandemcut-cli -- help-markdown > docs/cli.md) and commit it",
        first + 1
    );
}

#[test]
fn the_page_lists_visible_commands_and_leaves_hidden_ones_out() {
    let page = help_markdown();
    for heading in [
        "## `tandemcut new`",
        "### `tandemcut clip add`",
        "### `tandemcut render cancel`",
        "### `tandemcut models download`",
        "## Exit codes",
    ] {
        assert!(page.contains(&format!("\n{heading}\n")), "{heading}");
    }
    // A value that may be left out is written as `--help` writes it.
    assert!(page.contains("\n- `--muted [<MUTED>]`: "));
    for hidden in [
        "preview-copy",
        "`tandemcut help-markdown`\n",
        "--job",
        "`tandemcut help`",
    ] {
        assert!(!page.contains(hidden), "{hidden}");
    }
    // Global edit options are listed where they are given, and named under each subcommand.
    assert!(page.contains(
        "Also takes the options of `tandemcut clip`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`."
    ));
    // `<NAME>` and `*` read as written.
    assert!(page.contains("written as \\<NAME>.tandem.json."));
    assert!(page.contains("the only \\*.tandem.json"));
}
