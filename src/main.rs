#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
mod animation;
#[cfg(windows)]
mod config;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod ipc;
#[cfg(windows)]
mod layout;
#[cfg(windows)]
mod manager;
#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod tray;

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
        match run() {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("HyprWin: {error}");
                std::process::ExitCode::FAILURE
            }
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("HyprWin requires Windows.");
        std::process::ExitCode::FAILURE
    }
}

#[cfg(windows)]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    use std::path::PathBuf;

    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };

    let mut path = None;
    let mut allowlist = Vec::new();
    let mut http_port = None;
    let mut args = std::env::args_os().skip(1).peekable();
    match args.peek().and_then(|arg| arg.to_str()) {
        Some("send") => return ipc::send(args.skip(1)),
        Some("generate-definitions") => {
            use std::io::Write;

            args.next();
            match args.next() {
                None => std::io::stdout()
                    .lock()
                    .write_all(config::DEFINITIONS.as_bytes())?,
                Some(flag) if flag == "--output" => {
                    let path = PathBuf::from(args.next().ok_or("--output requires a path")?);
                    if args.next().is_some() {
                        return Err("usage: hyprwin generate-definitions [--output PATH]".into());
                    }
                    std::fs::File::create_new(&path)
                        .and_then(|mut file| file.write_all(config::DEFINITIONS.as_bytes()))
                        .map_err(|error| format!("{}: {error}", path.display()))?;
                }
                _ => return Err("usage: hyprwin generate-definitions [--output PATH]".into()),
            }
            return Ok(());
        }
        Some("pipe-name") => {
            if args.len() != 1 {
                return Err("pipe-name takes no arguments".into());
            }
            println!("{}", ipc::pipe_name()?);
            return Ok(());
        }
        _ => {}
    }
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") if path.is_none() => {
                path = Some(PathBuf::from(
                    args.next().ok_or("--config requires a path")?,
                ));
            }
            Some("--only-pid") => {
                let pid = args
                    .next()
                    .and_then(|value| value.to_str()?.parse::<u32>().ok())
                    .filter(|pid| *pid != 0)
                    .ok_or("--only-pid requires a nonzero process ID")?;
                allowlist.push(pid);
            }
            Some("--ipc-http") if http_port.is_none() => {
                http_port = Some(
                    args.next()
                        .and_then(|value| value.to_str()?.parse::<u16>().ok())
                        .ok_or("--ipc-http requires a TCP port (0 selects a free port)")?,
                );
            }
            Some("--help" | "-h") => {
                println!(
                    "HyprWin\nUsage: hyprwin [--config FILE_OR_DIRECTORY] [--only-pid PID]... [--ipc-http PORT]\n       hyprwin send COMMAND [ARG]\n       hyprwin pipe-name\n       hyprwin generate-definitions [--output PATH]"
                );
                return Ok(());
            }
            _ => {
                return Err(
                    format!("unknown or repeated argument: {}", arg.to_string_lossy()).into(),
                );
            }
        }
    }

    let path = path.map(std::path::absolute).transpose()?;
    let mut watch = if let Some(path) = &path {
        Some(config::ConfigWatch::new(path))
    } else if let Some(home) = std::env::home_dir() {
        let folder = home.join(".config").join("hyprwin");
        config::Config::ensure_default(&folder)?;
        Some(config::ConfigWatch::new(&folder))
    } else {
        None
    };
    let config = match &mut watch {
        Some(watch) => watch.load()?,
        None => config::Config::default(),
    };

    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    manager::run(config, allowlist, http_port, path, watch)
}
