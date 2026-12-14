# Upstream MCP references and compatibility notes

Source snapshots were retrieved on 2026-12-14 into the ignored local research directory .codex/upstream-mcp-20261214. No upstream package or runtime is required. WebJK's changes are independent native Rust implementations of the documented design ideas; upstream code, build scripts and dependencies were not vendored or executed.

| Repository and inspected commit | License at snapshot | Reviewed design |
| --- | --- | --- |
| [DesktopCommanderMCP](https://github.com/wonderwhy-er/DesktopCommanderMCP/tree/7dc1199ca663159fe57770a0b8b3ca78b715c908) | MIT | src/terminal-manager.ts: bounded foreground wait, paginated output, bounded buffer |
| [MCP servers](https://github.com/modelcontextprotocol/servers/tree/172e0d52ae4add9ce7bbade3bfa842fce34157ce) | MIT / Apache-2.0 transition; docs CC-BY-4.0 | src/filesystem/server.ts and lib.ts: multi-file reads, bounded edit-mismatch feedback |
| [MCP Rust SDK](https://github.com/modelcontextprotocol/rust-sdk/tree/5df076f0b7bdb831824c9d1ed9b0ec9329e7a26c) | MIT / Apache-2.0 transition; docs CC-BY-4.0 | crates/rmcp/src/task_manager.rs and transport: task/session protocol structure; future review, not implemented as SDK replacement |
| [FileMCP](https://github.com/anhnv02/file-mcp/tree/467e4af7e5070feb563880035b8e6992fe1195d3) | Apache-2.0 | windows/src/FileMCP.Core/ProcessRunner.cs: validate strings, bounded output, native process lifecycle |
| [Octofs](https://github.com/Muvon/octofs/tree/02685c4e60988f40796267d9b6d39fb6482ae7c0) | Apache-2.0 | src/mcp/fs/shell.rs and multi_edit.rs: same-process promotion to background, atomic multi-edit plan |
| [fs-mcp-rs](https://github.com/nihmadev/fs-mcp-rs/tree/26440603f4b19331c97a5b0071635278530a0e32) | GPL-3.0-or-later | comparison candidate only; no GPL source or dependency imported |
| [FastMCP](https://github.com/PrefectHQ/fastmcp/tree/bfec79100f4ffd5b2389a5136615ea1a377d3034) | Apache-2.0 | fastmcp_tasks: task management design, future review; no Python runtime added |

## WebJK 0.9.23

- Existing Compact 16 / Full 27 catalog stays the same size. Mixed read-only inspection extends read_text_files with optional kind=read/search/list/changes/instructions. Reuses existing path policy, file operations and profile parallelism, shared response budget and per-item errors. Legacy requests without kind retain their original responses. No generic unrestricted RPC batching.
- Optional background_after_seconds selects a managed background process and initially waits for completion up to 20 seconds. Same PID is retained; no command replay. Optional wait_seconds on status waits for new cursor output or completion; old calls are unchanged. Background processes outlive individual MCP calls, not the server process. No claim that host/client quotas or platform timeout can be extended.
- Background jobs scoped by OAuth grant owner (local admin retains existing all-job management), stopped on explicit revocation, bounded count and completed retention, capped spill file size. Existing Windows Job Object containment preserved. Running jobs not evicted. New waits are bounded to avoid hanging client requests.
- Typed input failures instead of fake paths, exact context-only hunk assertions allowed alongside actual changes, no fuzzy writes, bounded line-number suggestions on mismatch. Existing mutation receipts, journal recovery, instructions checks and path permissions are retained.
- Candidate future work: persistent task status (not persistent private SSE body), mixed batched process status, combined workflow inspection with richer evidence and continuation, parallel local search indexes only if measured; evaluate SDK interoperability without introducing a second runtime.

License provenance: the original license files are kept alongside each checked-out source snapshot. If any future change directly incorporates upstream code, verify the specific file's license and include the applicable attribution, license and NOTICE before distribution.

## WebJK 0.9.37

- Compared the independently documented specialist catalogs of [Desktop Commander](https://github.com/wonderwhy-er/DesktopCommanderMCP), [Windows-MCP](https://github.com/CursorTouch/Windows-MCP) and [Local Coding Agent](https://github.com/LongNgn204/local-coding-agent). WebJK retains the original Compact 16 and Full 27 tool names; Full adds eight native read-only specialists, and Compact uses their same operation names as mixed inspection kinds. No upstream source, packages or runtimes are incorporated.
- The project overview and lexical symbol scan are shared with command-candidate discovery; package script bodies are never executed by detection. Structured Git status uses scoped porcelain output and a status-list digest, with bounded literal-path diffs. Neither the Git operations nor the general command runner is an OS sandbox.
