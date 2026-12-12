# tandemcut-core

Project model, validation, edit operations, change log and file lock. Every editor (CLI, MCP server, app) changes a project only through the operations in this crate, so they all produce the same kind of file. See docs/project-format.md and decisions D7 and D8.
