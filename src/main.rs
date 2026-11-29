#[cfg(windows)]
mod animation;
#[cfg(windows)]
mod config;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod layout;
#[cfg(windows)]
mod manager;
#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod tray;

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    {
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
    let mut args = std::env::args_os().skip(1);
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
            Some("--help" | "-h") => {
                println!("HyprWin\nUsage: hyprwin [--config PATH] [--only-pid PID]...");
                return Ok(());
            }
            _ => {
                return Err(
                    format!("unknown or repeated argument: {}", arg.to_string_lossy()).into(),
                );
            }
        }
    }

    let config = if let Some(path) = path {
        config::Config::load(&path)?
    } else if let Some(home) = std::env::home_dir() {
        let path = home.join(".config").join("hyprwin").join("hyprwin.lua");
        if path.try_exists()? {
            config::Config::load(&path)?
        } else {
            config::Config::default()
        }
    } else {
        config::Config::default()
    };

    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    manager::run(config, allowlist)
}
