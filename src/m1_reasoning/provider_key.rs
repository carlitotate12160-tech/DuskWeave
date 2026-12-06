//! SDK-owned infrastructure credential resolution (environment or Linux protected file).
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::path::Path;

#[cfg(target_os = "linux")]
const MAX_KEY_FILE_BYTES: usize = 4096;
const DEEPSEEK_ENV: &str = "DEEPSEEK_API_KEY";
const DEEPSEEK_FILE_ENV: &str = "DEEPSEEK_API_KEY_FILE";

type Res<T> = Result<T, &'static str>;

pub(super) fn resolve(env_var: &str) -> Res<String> {
    let file_var = match env_var {
        DEEPSEEK_ENV => DEEPSEEK_FILE_ENV,
        _ => return Err("inference_unsupported_profile"),
    };
    if let Some(selector) = std::env::var_os(file_var) {
        if std::env::var_os(env_var).is_some() {
            return Err("live_key_invalid");
        }
        return from_file_selector(&selector);
    }
    from_env(env_var)
}

fn from_env(env_var: &str) -> Res<String> {
    let key = std::env::var(env_var).map_err(|_| "live_key_missing")?;
    if key.is_empty() || key.chars().any(char::is_control) {
        return Err("live_key_invalid");
    }
    Ok(key)
}

#[cfg(not(target_os = "linux"))]
fn from_file_selector(_selector: &OsStr) -> Res<String> {
    Err("live_key_invalid")
}

#[cfg(target_os = "linux")]
fn from_file_selector(selector: &OsStr) -> Res<String> {
    if selector.is_empty() {
        return Err("live_key_invalid");
    }
    let path = Path::new(selector);
    if !path.is_absolute() {
        return Err("live_key_invalid");
    }
    parse_key_bytes(read_protected_file(path)?)
}

#[cfg(target_os = "linux")]
fn read_protected_file(path: &Path) -> Res<Vec<u8>> {
    use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
    use std::io::Read;
    let fd = openat2(
        CWD,
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map_err(|_| "live_key_invalid")?;
    let file = std::fs::File::from(fd);
    qualify_fd(&file)?;
    let mut bytes = Vec::new();
    file.take((MAX_KEY_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "live_key_invalid")?;
    if bytes.len() > MAX_KEY_FILE_BYTES {
        return Err("live_key_invalid");
    }
    Ok(bytes)
}

#[cfg(target_os = "linux")]
fn qualify_fd(file: &std::fs::File) -> Res<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().map_err(|_| "live_key_invalid")?;
    qualify_stat(
        meta.is_file(),
        meta.nlink(),
        meta.uid(),
        meta.mode(),
        rustix::process::geteuid().as_raw(),
    )
}

#[cfg(target_os = "linux")]
pub(super) fn qualify_stat(is_file: bool, nlink: u64, uid: u32, mode: u32, euid: u32) -> Res<()> {
    let masked = mode & 0o7777;
    let valid = [
        is_file,
        nlink == 1,
        uid == 0 || uid == euid,
        masked == 0o400 || masked == 0o600,
    ];
    if valid.into_iter().all(|ok| ok) {
        Ok(())
    } else {
        Err("live_key_invalid")
    }
}

#[cfg(target_os = "linux")]
fn has_forbidden_char(c: char) -> bool {
    c.is_whitespace() || c.is_control()
}

#[cfg(target_os = "linux")]
pub(super) fn parse_key_bytes(bytes: Vec<u8>) -> Res<String> {
    if bytes.len() > MAX_KEY_FILE_BYTES {
        return Err("live_key_invalid");
    }
    let text = String::from_utf8(bytes).map_err(|_| "live_key_invalid")?;
    let token = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    if token.is_empty() || token.chars().any(has_forbidden_char) {
        return Err("live_key_invalid");
    }
    Ok(token.to_owned())
}
