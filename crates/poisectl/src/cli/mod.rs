//! CLI command modules for `poisectl`.

pub mod ai;
mod installed;
pub mod report;
pub mod sway;

pub fn print_help() {
    println!(
        "poisectl: talks to a running Poise\n\
         \n\
         USAGE:\n\
         \x20 poisectl [OPTIONS] <COMMAND...>         Run a sway or Poise command, as swaymsg does\n\
         \x20 poisectl [OPTIONS] -t <TYPE> [PAYLOAD]  Ask for something else (see TYPE)\n\
         \x20 poisectl [-s <PATH>] ping               Exit 0 when Poise answers\n\
         \x20 poisectl [-s <PATH>] debug dump         Tree, screens, planes and frame times\n\
         \x20 poisectl [-s <PATH>] debug gpu-memory   What the renderer holds on the GPU\n\
         \x20 poisectl [-s <PATH>] shortcuts          What each app may hear while another has the focus\n\
         \x20 poisectl report [SINCE]                 Logs for a bug report, in one file on this computer\n\
         \x20 poisectl [AI OPTIONS] ai <AI COMMAND>   For AI agents\n\
         \x20 poisectl [AI OPTIONS] mcp               The MCP server, on stdin and stdout\n\
         \n\
         OPTIONS:\n\
         \x20 -s, --socket <PATH>     Poise's socket (default: $SWAYSOCK)\n\
         \x20 -t, --type <TYPE>       command (default), get_workspaces, get_outputs, get_tree, get_marks,\n\
         \x20                         get_version, get_binding_modes, get_binding_state, get_inputs, get_seats,\n\
         \x20                         get_config, subscribe, send_tick\n\
         \x20 -r, --raw               Print the answer as it came, not indented\n\
         \x20 -h, --help              Print this\n\
         \x20 -V, --version           Print the version of poisectl (`-t get_version`: of the running Poise)\n\
         \n\
         AI OPTIONS, before `ai` or `mcp`:\n\
         \x20 --ai-socket <PATH>      The socket for agents (default: $POISE_AI_SOCK)\n\
         \x20 --token <TOKEN>         What this agent may do (default: $POISE_AI_TOKEN, else full control)\n\
         \n\
         AI COMMANDS (docs/AI_AGENTS.md):\n\
         \x20 snapshot\n\
         \x20 capture <window_id> <out.png> [--max-width <px>] [--approval-id <id>]\n\
         \x20 undo\n\
         \x20 redo\n\
         \x20 watch [--topics <window,workspace,focus,layout,annotation,layer,mode,input,approval>]\n\
         \x20 wait-window [--app-id <id>] [--title-contains <str>] [--workspace <ws>] [--annotation-status <st>] [--timeout-ms <ms>] [--include-existing]\n\
         \x20 token mint --agent <id> [--preset <observer|layout_copilot|sandboxed_runner|supervised_operator|admin>] [--workspaces <w1,w2>] [--caps <list>] [--read-only] [--inject-input] [--require-approval <c1,c2>] [--ttl-ms <ms>]\n\
         \x20 token revoke <token_id>\n\
         \x20 token list\n\
         \x20 audit [--agent <id>] [--outcome <allowed|denied|dry_run|pending_approval|failed>] [--since-seq <n>] [--limit <n>]\n\
         \x20 key <window_id> <key> [--modifiers <ctrl,shift,alt,super>] [--action <tap|press|release>]\n\
         \x20 type <window_id> <text...>\n\
         \x20 click <window_id> <x> <y> [--button <left|right|middle>] [--action <click|double_click|press|release|move>]\n\
         \x20 scroll <window_id> <x> <y> <dy> [--dx <dx>]\n\
         \x20 watch-visual <window_id> [--since-hash <hex>] [--min-change-ratio <0..1>] [--timeout-ms <ms>]\n\
         \x20 approvals [--status <pending|approved|rejected|expired>] [--agent <id>]\n\
         \x20 approve <approval_id>\n\
         \x20 reject <approval_id> [--reason <text>]\n\
         \x20 focus-guard [status | enable | disable] [--cooldown-ms <ms>] [--protect-focused <true|false>] [--protect-workspace <ws> ...]\n\
         \x20 describe\n\
         \x20 doctor\n\
         \x20 mcp-config [--token <tok>] [--preset <name>] [--agent <id>] [--workspaces <w1,w2>] [--ttl-ms <ms>] [--server-name <name>] [--bin <path>]"
    );
}
