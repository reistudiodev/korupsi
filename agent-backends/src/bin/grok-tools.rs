//! What Grok Build runs as its RTK hook and code-graph MCP server (see
//! `grok_tools`), on its own: the old Makelar panel's binary did this, and
//! tests/grok_live.rs drives it.

use agent_backends::{grok, grok_tools};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [grok::GRAPH_SERVER_FLAG] => grok_tools::run_graph_server(),
        [grok::RTK_HOOK_FLAG, rtk] => grok_tools::run_rtk_hook(rtk),
        _ => {
            eprintln!("usage: grok-tools {} | {} <rtk>", grok::GRAPH_SERVER_FLAG, grok::RTK_HOOK_FLAG);
            std::process::exit(2);
        }
    }
}
