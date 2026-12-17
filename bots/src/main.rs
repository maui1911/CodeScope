use std::path::Path;

use anyhow::{Context, Result, bail};
use codescope_bots::paths::HostPaths;
use codescope_bots::{attach, claude, connection, ctl, hook, mcp, serve, tools, wire};
#[cfg(unix)]
use codescope_bots::{egress, sandbox, slots};

const USAGE: &str = "usage: codescope-bots serve | paths | --version
       codescope-bots ctl pair [--device NAME] [--scopes read,chat,approve] [--pin]
       codescope-bots ctl pair --phone [--device NAME]
       codescope-bots ctl devices [revoke <id>]
       codescope-bots ctl secret NAME [--random | --ssh-key]
       codescope-bots hook pre-tool-use [--socket PATH]
       codescope-bots mcp [--socket PATH]
       codescope-bots sandbox -- PROGRAM [ARG…]
       codescope-bots relay [--socket PATH]
       codescope-bots connect HOST PORT [--socket PATH]
       codescope-bots attach BOT [CASE]
       codescope-bots sandboxes | sandboxed | terminal SOCKET";

/// `attach`: joins an attached session on `bot`'s `case` and exits with its code.
fn join(bot: &str, case: Option<&str>) -> Result<()> {
    let case = match case {
        Some(text) => Some(attach::case_of(text).with_context(|| format!("{text} is no case"))?),
        None => None,
    };
    let request = attach::Request {
        bot: bot.to_string(),
        case,
    };
    #[cfg(unix)]
    {
        let code = attach::client(&HostPaths::detect()?.attach_socket(), &request)?;
        std::process::exit(code)
    }
    #[cfg(not(unix))]
    {
        let _ = request;
        bail!("attach runs on the host, which runs on Linux")
    }
}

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
        ["ctl", "secret", name, how @ ..] => {
            println!("{}", ctl::secret(&HostPaths::detect()?, name, how)?)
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
        ["mcp"] => mcp::run(Path::new(wire::SOCKET), &tools::catalog())?,
        ["mcp", "--socket", socket] => mcp::run(Path::new(socket), &tools::catalog())?,
        ["mcp", "--socket", socket, claude::WORKING_OUT] => {
            mcp::run(Path::new(socket), &connection::working::catalog())?
        }
        #[cfg(unix)]
        ["sandbox", "--", program, args @ ..] => {
            return Err(sandbox::start(Path::new(egress::SOCKET), program, args));
        }
        #[cfg(unix)]
        ["relay"] => sandbox::relay(Path::new(egress::SOCKET))?,
        #[cfg(unix)]
        ["relay", "--socket", socket] => sandbox::relay(Path::new(socket))?,
        #[cfg(unix)]
        ["connect", host, port] => {
            sandbox::connect(host, port.parse()?, Path::new(egress::SOCKET))?
        }
        #[cfg(unix)]
        ["connect", host, port, "--socket", socket] => {
            sandbox::connect(host, port.parse()?, Path::new(socket))?
        }
        #[cfg(unix)]
        ["sandboxes"] => {
            let paths = HostPaths::detect()?;
            paths.ensure_dirs()?;
            slots::make_folders(&paths.slots_dir())?
        }
        #[cfg(unix)]
        ["sandboxed"] => slots::inside::serve(Path::new(slots::HOST))?,
        #[cfg(unix)]
        ["terminal", socket] => std::process::exit(slots::terminal::join(Path::new(socket))?),
        ["attach", bot] => join(bot, None)?,
        ["attach", bot, case] => join(bot, Some(case))?,
        ["--version"] => println!("{}", codescope_bots::VERSION),
        _ => bail!("{USAGE}"),
    }
    Ok(())
}
