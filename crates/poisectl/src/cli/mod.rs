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
           poisectl [--ai-socket PATH] [--token TOKEN] ai recipe <name> [--workspace <ws>] [--target-window <id>] [--dry-run]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai watch [--topics <window,workspace,focus,layout,annotation,layer,mode,input>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai wait-window [--app-id <id>] [--title-contains <str>] [--workspace <ws>] [--annotation-status <st>] [--timeout-ms <ms>] [--include-existing]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai workspace create <name> [--owner <owner>] [--width <px>] [--height <px>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai workspace destroy <name>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai peek <workspace|off> [--style <pip|split>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai preview [--commands <cmds> | --recipe <name> | --layout <mode>] [--workspace <ws>] [--target-window <id>] [--label <label>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai commit-preview\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai cancel-preview\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai token mint --agent <id> [--preset <observer|layout_copilot|sandboxed_runner|supervised_operator|admin>] [--workspaces <w1,w2>] [--caps <list>] [--read-only] [--inject-input] [--require-approval <c1,c2>] [--ttl-ms <ms>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai token revoke <token_id>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai token list\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai audit [--agent <id>] [--outcome <allowed|denied|dry_run|failed>] [--since-seq <n>] [--limit <n>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai solve [--workspace <ws>] [--constraints <json> | --pane <id:role[:weight[:edge[:min_w:min_h:aspect]]]> ...] [--gap <px>] [--dry-run] [--preview] [--label <label>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai key <window_id> <key> [--modifiers <ctrl,shift,alt,super>] [--action <tap|press|release>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai type <window_id> <text...>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai click <window_id> <x> <y> [--button <left|right|middle>] [--action <click|double_click|press|release|move>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai scroll <window_id> <x> <y> <dy> [--dx <dx>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai workflow run <plan.json|->\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai profile list\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai profile save <name> [--workspace <ws>] [--description <desc>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai profile apply <name> [--workspace <ws>] [--dry-run] [--preview]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai profile delete <name>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai hud [on|off|toggle]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai rule add [--id <id>] [--app-id <glob>] [--title-contains <str>] [--initial-only] [--workspace <ws>] [--auto-create-agent-workspace] [--floating <true|false>] [--mark <m>] [--badge <b>] [--status <s>] [--owner <o>] [--focus-policy <focus|no_focus|peek>] [--priority <n>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai rule remove <id>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai rule list\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai watch-visual <window_id> [--since-hash <hex>] [--min-change-ratio <0..1>] [--timeout-ms <ms>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai config export [--format <json|toml>] [--output <path>] [--include-builtins]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai config import <path|-> [--format <json|toml>] [--replace]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai timeline list [--since-seq <n>] [--actor <actor>] [--limit <n>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai timeline diff <from_seq> <to_seq>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai timeline mark <label...>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai timeline restore <seq> [--dry-run] [--preview]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai timeline scrub [on|off|toggle] [--seq <n>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai telemetry\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai do \"<intent>\" [--preview|--dry-run]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai palette [query] [--on|--off]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai callout set <window_id> <x> <y> <w> <h> [--id <id>] [--kind <highlight|bounding_box|pointer_beacon|callout_card>] [--accent <info|warning|success|urgent>] [--label <text>] [--step <n>] [--expires-ms <ms>] [--replace]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai callout clear [--window <id>] [--ids <id1,id2>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai callout list\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai spotlight on [--window <id> ...] [--region <win:x,y,w,h> ...] [--dim <0..0.95>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai spotlight off\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai spotlight status\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai walkthrough start <guide.json|->\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai walkthrough next|prev|goto <index>|stop|status\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai approvals [--status <pending|approved|rejected|expired>] [--agent <id>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai approve <approval_id>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai reject <approval_id> [--reason <text>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai focus-guard [status | enable | disable] [--cooldown-ms <ms>] [--protect-focused <true|false>] [--protect-workspace <ws> ...]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai describe\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai doctor\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai mcp-config [--token <tok>] [--preset <name>] [--agent <id>] [--workspaces <w1,w2>] [--ttl-ms <ms>] [--server-name <name>] [--bin <path>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai handoff create --workspace <ws> --summary <text> [--to <agent>] [--windows <id1,id2>] [--item <label> ...]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai handoff list [--to <agent>] [--workspace <ws>] [--state <open|claimed|completed|cancelled>]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai handoff claim <handoff_id>\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] ai handoff complete <handoff_id> [--resolution <text>] [--cancel]\n  \
           poisectl [--ai-socket PATH] [--token TOKEN] mcp"
    );
}
