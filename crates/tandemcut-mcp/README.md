# tandemcut-mcp

The MCP server (library, started by `tandemcut mcp`): every `tandemcut-core` operation as a tool, plus `summary`, `get_project`, `history`, `undo` and `redo`, `preview_frame` and `contact_sheet`, which return a JPEG the agent sees inline, `add_media`, and `transcribe` with `transcribe_status`, which run `tandemcut transcribe` as a background job, and `render` (an MCP task where the client supports tasks) with `render_start`, `render_status` and `render_cancel`, which run `tandemcut render --detach`. Built on `rmcp`. See decision D9.
