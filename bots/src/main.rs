use std::path::Path;

use anyhow::{Result, bail};
use codescope_bots::paths::HostPaths;
use codescope_bots::{ctl, hook, mcp, serve, wire};

const USAGE: &str = "usage: codescope-bots serve | paths | --version
       codescope-bots ctl pair [--device NAME] [--scopes read,chat,approve]
       codescope-bots ctl devices [revoke <id>]
       codescope-bots hook pre-tool-use [--socket PATH]
       codescope-bots mcp [--socket PATH]";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["paths"] => {
            let paths = HostPaths::detect()?;
            println!("config  {}", paths.config_dir.display());
            println!("state   {}", paths.state_dir.display());
            println!("run     {}", paths.run_dir.display());
            println!("port    {}", paths.port);
        }
        ["serve"] => {
            let paths = HostPaths::detect()?;
            tokio::runtime::Runtime::new()?.block_on(serve::serve(&paths))?;
        }
        ["ctl", "pair", flags @ ..] => println!("{}", ctl::pair(&HostPaths::detect()?, flags)?),
        ["ctl", "devices"] => println!("{}", ctl::list(&HostPaths::detect()?)?),
        ["ctl", "devices", "revoke", id] => {
            println!("{}", ctl::revoke(&HostPaths::detect()?, id)?)
        }
        ["hook", "pre-tool-use"] => {
            println!("{}", hook::run(Path::new(wire::SOCKET), hook::DEADLINE))
        }
        ["hook", "pre-tool-use", "--socket", socket] => {
            println!("{}", hook::run(Path::new(socket), hook::DEADLINE))
        }
        ["hook", ..] => {
            eprintln!("{USAGE}");
            println!(
                "{}",
                hook::output(&wire::Verdict::deny(hook::MISCONFIGURED))
            )
        }
        ["mcp"] => mcp::run(Path::new(wire::SOCKET))?,
        ["mcp", "--socket", socket] => mcp::run(Path::new(socket))?,
        ["--version"] => println!("codescope-bots {}", env!("CARGO_PKG_VERSION")),
        _ => bail!("{USAGE}"),
    }
    Ok(())
}
