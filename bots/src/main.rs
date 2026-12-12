use anyhow::{Result, bail};
use codescope_bots::paths::HostPaths;
use codescope_bots::{ctl, serve};

const USAGE: &str = "usage: codescope-bots serve | paths | --version
       codescope-bots ctl pair [--device NAME] [--scopes read,chat,approve]
       codescope-bots ctl devices [revoke <id>]";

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
        ["--version"] => println!("codescope-bots {}", env!("CARGO_PKG_VERSION")),
        _ => bail!("{USAGE}"),
    }
    Ok(())
}
