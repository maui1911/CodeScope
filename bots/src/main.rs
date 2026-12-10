use anyhow::{Result, bail};
use codescope_bots::paths::HostPaths;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["paths"] => {
            let paths = HostPaths::detect()?;
            println!("config  {}", paths.config_dir.display());
            println!("state   {}", paths.state_dir.display());
            println!("run     {}", paths.run_dir.display());
            println!("port    {}", paths.port);
            Ok(())
        }
        ["--version"] => {
            println!("codescope-bots {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => bail!("usage: codescope-bots paths | --version"),
    }
}
