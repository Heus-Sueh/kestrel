# M7c Design Spec — MCP Client & Tool Calling

**Date:** 2026-12-06  
**Milestone:** `M7c` (third sequential sub-milestone of `M7 — Advanced Capabilities`)  
**Branch:** `feat/m7c-mcp-tool-calling`

## 1. Goals & Security Invariants

1. **Strict Capability Gating (`ModelCapabilities::supports_tools`):**
   - Outgoing `ChatRequest.tools` is populated ONLY when the resolved effective model capabilities report `supports_tools == CapabilitySupport::Supported` (via provider metadata such as Lemonade `"tools"`/`"tool-calling"` labels, or explicit user override in `Models → Options`).
   - Models without `supports_tools == Supported` receive zero tool definitions and zero wire changes.
2. **Explicit User Approval Before Every Tool Execution:**
   - No MCP tool is ever executed automatically.
   - Each requested tool call suspends the background agentic turn, emits `ControlEvent::ToolApprovalRequested`, and waits on an explicit `AppCommand::RespondToolApproval` (`Approve` or `Deny`) or stream cancellation (`CancelGeneration` / `Shutdown`).
   - Tool rounds are strictly bounded (`MAX_TOOL_ROUNDS = 8`) to prevent runaway loops.
3. **Pure-Rust Stdio MCP Client (JSON-RPC 2.0, MCP `2024-11-05`):**
   - `McpClient` port in `kestrel-core` implemented by `StdioMcpClient` in `kestrel-providers` with zero new external dependencies.
   - Performs `initialize` -> `notifications/initialized` -> `tools/list` -> `tools/call` over newline-delimited stdio, qualifies tool names (`mcp__<server>__<tool>`) to prevent collisions across servers, enforces 30 s per-call timeout and 64 KiB output cap, and kills all child processes cleanly on disconnect/shutdown.
4. **Versioned SQLite Persistence (`schema_version = 2`):**
   - Forward migration `MIGRATION_V2_SQL` adds `mcp_servers` table (`id, name, command, args_json, env_json, enabled, created_at, updated_at`) while preserving 100% of existing v1 data.
   - Tool calls and tool results persist natively in `messages` (`MessageRole::Assistant` with `metadata.tool_calls` and `MessageRole::Tool` with `metadata.tool_call_id` / `tool_name` / `is_error`).
5. **Native UI (`kestrel-ui`):**
   - `Settings → Tools` tab to add, edit, delete, connect/refresh, disconnect, and inspect tools from MCP stdio servers.
   - Explicit approval modal (`fastframe_ui::Dialog`) displaying server, tool name, and formatted JSON arguments with **Approve** and **Deny** actions.
   - Collapsible `Tool` result cards in the chat stream and `Tools (Function Calling)` capability override in `Models → Options`.

## 2. Verification Criteria

1. `kestrel-core`: tool capability gating, approval-required execution, deny path feeding error result back to model, bounded rounds, cancellation while awaiting approval, multi-turn history reconstruction of `tool_calls` + `MessageRole::Tool`.
2. `kestrel-storage`: v1 -> v2 SQLite migration preserving existing conversations, `McpServerRepository` CRUD round-trip.
3. `kestrel-providers`: OpenAI/Lemonade wire serialization of `tools`, assistant `tool_calls`, `role: "tool"`, SSE streaming `delta.tool_calls` reassembly, and real stdio JSON-RPC 2.0 round-trip against an in-test mock MCP server process!
4. `kestrel-ui`: `Settings → Tools` CRUD & status display, Tool Approval dialog Approve/Deny dispatch, collapsible tool result card rendering, zero idle repaints, AccessKit labels.
5. `kestrel-desktop` E2E: real mock stdio MCP server + `SqliteStore` (v2) + `StdioMcpClient` + `wiremock` OpenAI/Lemonade server executing the complete `user prompt -> tool_call -> user approves -> MCP tools/call -> tool result persisted -> final assistant answer` loop cleanly.
