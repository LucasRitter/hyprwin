use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_ANY, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::{PCWSTR, w};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const VALUE: PCWSTR = w!("HyprWin");

pub fn enabled() -> windows::core::Result<bool> {
    let mut size = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            VALUE,
            RRF_RT_ANY,
            None,
            None,
            Some(&mut size),
        )
    };
    match status {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(false),
        status => status.ok().map(|()| true),
    }
}

pub fn toggle(config: Option<&Path>) -> Result<(), Box<dyn std::error::Error>> {
    if enabled()? {
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE) };
        if !matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
            status.ok()?;
        }
        return Ok(());
    }

    let command = command_line(&std::env::current_exe()?, config)?;
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            VALUE,
            REG_SZ.0,
            Some(command.as_ptr().cast()),
            (command.len() * size_of::<u16>()) as u32,
        )
        .ok()?;
    }
    Ok(())
}

fn command_line(exe: &Path, config: Option<&Path>) -> io::Result<Vec<u16>> {
    let mut command = Vec::new();
    append_path(&mut command, exe);
    if let Some(config) = config {
        command.extend(" --config ".encode_utf16());
        append_path(&mut command, config);
    }
    // Windows limits Run commands to 260 characters.
    if command.len() > 260 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The login command exceeds 260 characters.",
        ));
    }
    command.push(0);
    Ok(command)
}

fn append_path(command: &mut Vec<u16>, path: &Path) {
    let quote = u16::from(b'"');
    let slash = u16::from(b'\\');
    command.push(quote);
    command.extend(path.as_os_str().encode_wide());
    // Windows paths cannot contain quotes. Double trailing backslashes before the closing quote.
    let trailing = command
        .iter()
        .rev()
        .take_while(|&&unit| unit == slash)
        .count();
    command.extend(std::iter::repeat_n(slash, trailing));
    command.push(quote);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_command_quotes_paths_and_keeps_the_explicit_config() {
        let exe = Path::new(r"C:\My Apps\HyprWin.exe");
        let config = Path::new(r"C:\My Config\");
        let command = command_line(exe, Some(config)).unwrap();
        assert_eq!(command.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&command[..command.len() - 1]).unwrap(),
            r#""C:\My Apps\HyprWin.exe" --config "C:\My Config\\""#
        );
        let long = "x".repeat(260);
        assert!(command_line(exe, Some(Path::new(&long))).is_err());
    }
}
