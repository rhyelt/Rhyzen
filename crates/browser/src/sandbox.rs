//! Limits on what this process may do, so that a bug exploited by a web page
//! has less to work with. Linux only (Landlock).
//!
//! This is not a full sandbox: reading files and using the network stay
//! allowed, and so do sockets of the desktop session.

use std::path::{Path, PathBuf};

/// From here on, write files only where the browser needs to, and run programs
/// only from the system. Returns what was achieved, for the log.
#[cfg(target_os = "linux")]
pub fn restrict(extra: Option<&Path>) -> Result<&'static str, String> {
    use landlock::{ABI, AccessFs, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus};
    let abi = ABI::V5;
    let home = crate::download::home_dir().ok_or("no home directory")?;
    let data = std::env::var_os("XDG_DATA_HOME").map_or_else(|| home.join(".local/share"), PathBuf::from);
    let mut writable: Vec<PathBuf> = vec![data.join("rhyzen"), home.join("Downloads"), home.join(".cache"), "/tmp".into(), "/dev".into(), "/proc/self".into()];
    writable.extend(std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from));
    writable.extend(extra.map(Path::to_owned));
    writable.extend(std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from));
    for dir in &writable[..2] {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let writes = AccessFs::from_write(abi);
    let err = |e: landlock::RulesetError| e.to_string();
    let mut rules = Ruleset::default().handle_access(writes | AccessFs::Execute).map_err(err)?.create().map_err(err)?;
    for dir in writable {
        if let Ok(fd) = PathFd::new(&dir) {
            rules = rules.add_rule(PathBeneath::new(fd, writes)).map_err(err)?;
        }
    }
    // The dynamic loader, drivers and `gdbus` live here.
    for dir in ["/usr", "/bin", "/lib", "/lib64", "/opt", "/nix"] {
        if let Ok(fd) = PathFd::new(dir) {
            rules = rules.add_rule(PathBeneath::new(fd, AccessFs::Execute)).map_err(err)?;
        }
    }
    match rules.restrict_self().map_err(err)?.ruleset {
        RulesetStatus::FullyEnforced => Ok("file writes and program launches are restricted"),
        RulesetStatus::PartiallyEnforced => Ok("file writes are partly restricted (older kernel)"),
        RulesetStatus::NotEnforced => Err("this kernel has no Landlock".into()),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn restrict(_: Option<&Path>) -> Result<&'static str, String> {
    Err("not supported on this system".into())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn writes_outside_the_allowed_places_fail() {
        // Landlock limits only this thread and those it starts.
        std::thread::spawn(|| {
            if super::restrict(None).is_err() {
                return;
            }
            let outside = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("sandbox-probe");
            let denied = std::fs::write(&outside, b"x").map_err(|e| e.kind());
            let _ = std::fs::remove_file(&outside);
            assert_eq!(denied, Err(std::io::ErrorKind::PermissionDenied));
            let inside = std::env::temp_dir().join(format!("rz-sandbox-{}", std::process::id()));
            std::fs::write(&inside, b"x").unwrap();
            std::fs::remove_file(inside).unwrap();
        })
        .join()
        .unwrap();
    }
}
