//! `arsenal-share`: the sharing service. Arsenal starts it; it can also be run by hand.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use arsenal_share::service::{run, Config, Role, Timing};

const HELP: &str = "\
Arsenal Share - moves Pesticide changes between Arma Reforger servers.

Usage:
  arsenal-share -f <folder> -i <server-id> -r master -l <address:port>
  arsenal-share -f <folder> -i <server-id> -r member -m <address:port> [-c <code>]

Options:
  -f, --folder <path>      The server's Pesticide folder (it must already exist)
  -i, --server-id <id>     A name for this server, the same every time
  -r, --role <role>        master or member
  -l, --listen <addr>      Master only: where to listen, such as 0.0.0.0:7420
  -m, --master <addr>      Member only: the master's address, such as 192.168.1.10:7420
  -c, --code <code>        Member only: the one-time join code from the master (first start only)
  -h, --help               Show this help
  -V, --version            Show the version

All traffic between servers is encrypted.
After Promote To Master, the group's own record decides the role, not --role.
To stop the service, create a file named stop in the Share folder inside the Pesticide folder.
";

fn main() -> ExitCode {
    match parse(std::env::args().skip(1).collect()) {
        Ok(Some(config)) => {
            match run(config, Arc::new(AtomicBool::new(false)), None) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("{err}");
                    ExitCode::from(2)
                }
            }
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}\n\n{HELP}");
            ExitCode::from(1)
        }
    }
}

fn parse(args: Vec<String>) -> Result<Option<Config>, String> {
    let mut folder = None;
    let mut server_id = None;
    let mut role = None;
    let mut listen = None;
    let mut master = None;
    let mut code = None;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let mut value = |name: &str| iter.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("arsenal-share {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-f" | "--folder" => folder = Some(PathBuf::from(value("--folder")?)),
            "-i" | "--server-id" => server_id = Some(value("--server-id")?),
            "-r" | "--role" => role = Some(value("--role")?),
            "-l" | "--listen" => listen = Some(value("--listen")?),
            "-m" | "--master" => master = Some(value("--master")?),
            "-c" | "--code" => code = Some(value("--code")?),
            other => return Err(format!("Unknown option: {other}")),
        }
    }

    let folder = folder.ok_or("--folder is required")?;
    let server_id = server_id.ok_or("--server-id is required")?;
    if server_id.contains(['\t', '\n', ' ']) {
        return Err("--server-id cannot contain spaces or tabs".into());
    }
    let role = match role.as_deref() {
        Some("master") => Role::Master {
            listen: listen.ok_or("--listen is required for the master")?,
        },
        Some("member") => Role::Member {
            master: master.ok_or("--master is required for a member")?,
        },
        Some(other) => return Err(format!("Unknown role: {other} (use master or member)")),
        None => return Err("--role is required".into()),
    };
    Ok(Some(Config {
        folder,
        server_id,
        role,
        join_code: code.unwrap_or_default(),
        timing: Timing::default(),
    }))
}
