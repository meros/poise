//! CLI command modules for `poisectl`.

pub mod ai;
pub mod sway;

pub fn print_help() {
    println!(
        "poisectl — Sway-compatible IPC, AI control plane, and MCP client for Poise\n\n\
         USAGE:\n  \
           poisectl [-s SOCKET] [-t TYPE] [-r] [PAYLOAD...]\n  \
           poisectl [-s SOCKET] debug dump    Tree, outputs, DRM planes and frame stats\n  \
           poisectl [-s SOCKET] debug gpu-memory  What the renderer holds on the GPU, by kind\n  \
           poisectl [-s SOCKET] ping          Exit 0 when the compositor answers IPC\n  \
           poisectl --version                 Print the version of poisectl (-t get_version: of the session)\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai snapshot\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai capture <window_id> <out.png> [--max-width <px>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai undo\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai redo\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai watch [--topics <window,workspace,focus,layout,annotation,layer,mode,input,approval>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai wait-window [--app-id <id>] [--title-contains <str>] [--workspace <ws>] [--annotation-status <st>] [--timeout-ms <ms>] [--include-existing]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai token mint --agent <id> [--preset <observer|layout_copilot|sandboxed_runner|supervised_operator|admin>] [--workspaces <w1,w2>] [--caps <list>] [--read-only] [--inject-input] [--require-approval <c1,c2>] [--ttl-ms <ms>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai token revoke <token_id>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai token list\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai audit [--agent <id>] [--outcome <allowed|denied|dry_run|failed>] [--since-seq <n>] [--limit <n>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai key <window_id> <key> [--modifiers <ctrl,shift,alt,super>] [--action <tap|press|release>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai type <window_id> <text...>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai click <window_id> <x> <y> [--button <left|right|middle>] [--action <click|double_click|press|release|move>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai scroll <window_id> <x> <y> <dy> [--dx <dx>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai watch-visual <window_id> [--since-hash <hex>] [--min-change-ratio <0..1>] [--timeout-ms <ms>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai approvals [--status <pending|approved|rejected|expired>] [--agent <id>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai approve <approval_id>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai reject <approval_id> [--reason <text>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai focus-guard [status | enable | disable] [--cooldown-ms <ms>] [--protect-focused <true|false>] [--protect-workspace <ws> ...]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai describe\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai doctor\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai mcp-config [--token <tok>] [--preset <name>] [--agent <id>] [--workspaces <w1,w2>] [--ttl-ms <ms>] [--server-name <name>] [--bin <path>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] mcp"
    );
}
