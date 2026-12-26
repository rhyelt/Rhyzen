//! Saving responses the browser does not render.

use rz_net::Response;
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Where the HTTP cache lives.
pub fn cache_dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
    } else if cfg!(target_os = "macos") {
        home_dir()?.join("Library/Caches")
    } else {
        std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| Some(home_dir()?.join(".cache")))?
    };
    Some(base.join("rhyzen"))
}

/// A bare file name with nothing that could escape the directory, hide the
/// file or be a reserved device name.
pub fn safe_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut name: String = base
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) || matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}') { '_' } else { c })
        .take(120)
        .collect();
    name = name.trim_matches([' ', '.']).to_owned();
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(&*stem, "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit()));
    if name.is_empty() {
        "download".into()
    } else if reserved {
        format!("_{name}")
    } else {
        name
    }
}

fn file_name(res: &Response) -> String {
    let from_header = res
        .headers
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').find_map(|p| p.trim().strip_prefix("filename=")))
        .map(|n| n.trim_matches('"').to_owned());
    let from_url = res.url.path_segments().and_then(|mut s| s.next_back()).map(str::to_owned);
    safe_name(&from_header.or(from_url).unwrap_or_default())
}

/// Write without ever replacing an existing file; the file is not executable.
fn create(dir: &Path, name: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    let (stem, ext) = name.rsplit_once('.').map_or((name, String::new()), |(s, e)| (s, format!(".{e}")));
    for i in 0..1000 {
        let path = dir.join(if i == 0 { name.to_owned() } else { format!("{stem} ({i}){ext}") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                f.write_all(data)?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

pub fn save(res: &Response) -> std::io::Result<PathBuf> {
    let dir = home_dir().ok_or(std::io::ErrorKind::NotFound)?.join("Downloads");
    std::fs::create_dir_all(&dir)?;
    create(&dir, &file_name(res), &res.body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_names_are_neutralised() {
        assert_eq!(safe_name("../../.bashrc"), "bashrc");
        assert_eq!(safe_name("..\\..\\evil.exe"), "evil.exe");
        assert_eq!(safe_name(".."), "download");
        assert_eq!(safe_name("nul.txt"), "_nul.txt");
        assert_eq!(safe_name("a\u{202E}fdp.exe"), "a_fdp.exe");
    }
}
