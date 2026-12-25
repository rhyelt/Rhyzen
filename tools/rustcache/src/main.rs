//! `rustcache`: a `RUSTC_WRAPPER` that keeps compiled libraries.
//!
//! An entry is found by the compiler version, its arguments, the working
//! directory and Cargo's environment. It is used only if every source file,
//! dependency library and `env!` variable recorded for it is unchanged.
//!
//! Not cached: binaries and anything else that is linked into a program,
//! incremental builds, and crates that bundle static native libraries.
//! Entries are tied to their target directory path.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::SystemTime;

const DEFAULT_LIMIT: u64 = 10 << 30;

fn main() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|a| a.to_str()) {
        Some("--stats") => return stats(),
        Some("--clear") => return clear(),
        Some("--help") | None => {
            eprintln!("usage: RUSTC_WRAPPER=rustcache cargo build | rustcache --stats | rustcache --clear");
            return ExitCode::from(2);
        }
        _ => {}
    }
    let rustc = args.remove(0);
    match Job::parse(&args) {
        Some(job) => cached(&rustc, &args, &job),
        None => pass_through(&rustc, &args),
    }
}

fn pass_through(rustc: &OsStr, args: &[OsString]) -> ExitCode {
    match Command::new(rustc).args(args).status() {
        Ok(s) => ExitCode::from(s.code().map_or(1, |c| c as u8)),
        Err(e) => {
            eprintln!("rustcache: cannot run {}: {e}", rustc.to_string_lossy());
            ExitCode::FAILURE
        }
    }
}

/// A compilation worth caching.
#[derive(Debug)]
struct Job {
    name: String,
    extra: String,
    out_dir: PathBuf,
    externs: Vec<PathBuf>,
}

impl Job {
    fn parse(args: &[OsString]) -> Option<Job> {
        let args: Vec<&str> = args.iter().map(|a| a.to_str()).collect::<Option<_>>()?;
        let (mut name, mut out_dir, mut extra) = (None, None, String::new());
        let (mut externs, mut types, mut emit) = (Vec::new(), Vec::new(), "");
        let mut i = 0;
        while i < args.len() {
            // Options come as `--flag value`, `--flag=value` or `-Cvalue`.
            let (flag, value) = match args[i].split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f, Some(v)),
                _ if args[i].len() > 2 && (args[i].starts_with("-C") || args[i].starts_with("-l")) => (&args[i][..2], Some(&args[i][2..])),
                _ => (args[i], None),
            };
            let takes_value = matches!(flag, "--crate-name" | "--crate-type" | "--out-dir" | "--emit" | "--extern" | "-C" | "-l");
            let value = match value {
                Some(v) => v,
                None if takes_value => {
                    i += 1;
                    args.get(i)?
                }
                None => "",
            };
            match flag {
                "--crate-name" => name = Some(value.to_owned()),
                "--crate-type" => types.extend(value.split(',')),
                "--out-dir" => out_dir = Some(PathBuf::from(value)),
                "--emit" => emit = value,
                "--extern" => externs.extend(value.split_once('=').map(|(_, p)| PathBuf::from(p))),
                "-C" if value.starts_with("incremental=") => return None,
                "-C" => {
                    if let Some(v) = value.strip_prefix("extra-filename=") {
                        extra = v.to_owned();
                    }
                }
                // Static native libraries are copied into the rlib.
                "-l" if value.starts_with("static") => return None,
                _ => {}
            }
            i += 1;
        }
        let libraries = !types.is_empty() && types.iter().all(|t| matches!(*t, "lib" | "rlib" | "proc-macro"));
        // `dep-info` is how the inputs of an entry are known.
        if !libraries || !emit.split(',').any(|e| e == "dep-info") {
            return None;
        }
        Some(Job { name: name?, extra, out_dir: out_dir?, externs })
    }

    /// The files this compilation can write.
    fn outputs(&self) -> Vec<String> {
        let (n, x) = (&self.name, &self.extra);
        vec![format!("lib{n}{x}.rlib"), format!("lib{n}{x}.rmeta"), format!("lib{n}{x}.so"), format!("{n}{x}.d")]
    }
}

fn cache_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("RUSTCACHE_DIR") {
        return Some(d.into());
    }
    Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache/rustcache"))
}

fn file_hash(path: &Path) -> Option<String> {
    let mut h = blake3::Hasher::new();
    h.update_reader(std::fs::File::open(path).ok()?).ok()?;
    Some(h.finalize().to_hex().to_string())
}

/// Identifies what is being asked of which compiler.
fn key(rustc: &OsStr, args: &[OsString], job: &Job) -> Option<String> {
    let mut h = blake3::Hasher::new();
    let mut add = |bytes: &[u8]| {
        h.update(&(bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    };
    let version = Command::new(rustc).arg("-vV").output().ok().filter(|o| o.status.success())?;
    add(&version.stdout);
    for a in args {
        add(a.as_encoded_bytes());
    }
    add(std::env::current_dir().ok()?.as_os_str().as_encoded_bytes());
    let mut vars: Vec<_> = std::env::vars_os()
        .filter(|(k, _)| {
            let k = k.to_string_lossy();
            (k.starts_with("CARGO_") && k != "CARGO_MAKEFLAGS") || k == "OUT_DIR" || k == "RUSTFLAGS"
        })
        .collect();
    vars.sort();
    for (k, v) in vars {
        add(k.as_encoded_bytes());
        add(v.as_encoded_bytes());
    }
    for path in &job.externs {
        add(file_hash(path)?.as_bytes());
    }
    Some(h.finalize().to_hex().to_string())
}

/// Source files and `env!` variables listed in a rustc dep-info file.
fn parse_dep_info(text: &str) -> (Vec<String>, Vec<(String, Option<String>)>) {
    let (mut files, mut vars) = (Vec::new(), Vec::new());
    for line in text.lines() {
        if let Some(var) = line.strip_prefix("# env-dep:") {
            match var.split_once('=') {
                Some((k, v)) => vars.push((k.to_owned(), Some(unescape(v)))),
                None => vars.push((var.to_owned(), None)),
            }
        } else if let Some(file) = line.strip_suffix(':') {
            // Each input also appears as a rule with no prerequisites.
            files.push(file.replace("\\ ", " "));
        }
    }
    (files, vars)
}

fn unescape(v: &str) -> String {
    let mut out = String::new();
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            },
            c => out.push(c),
        }
    }
    out
}

/// What must still hold for an entry to be used, one fact per line.
fn manifest(dep_info: &str) -> Option<String> {
    let (files, vars) = parse_dep_info(dep_info);
    let mut out = String::new();
    for f in files {
        writeln!(out, "file\t{}\t{f}", file_hash(Path::new(&f))?).ok()?;
    }
    for (k, v) in vars {
        writeln!(out, "env\t{}\t{k}", env_hash(v.as_deref())).ok()?;
    }
    Some(out)
}

fn env_hash(v: Option<&str>) -> String {
    v.map_or_else(|| "unset".to_owned(), |v| blake3::hash(v.as_bytes()).to_hex().to_string())
}

fn still_valid(manifest: &str) -> bool {
    manifest.lines().all(|line| {
        let mut parts = line.splitn(3, '\t');
        match (parts.next(), parts.next(), parts.next()) {
            (Some("file"), Some(hash), Some(path)) => file_hash(Path::new(path)).is_some_and(|h| h == hash),
            (Some("env"), Some(hash), Some(name)) => env_hash(std::env::var(name).ok().as_deref()) == hash,
            _ => false,
        }
    })
}

/// Copy a cached entry into place and repeat what the compiler said.
fn restore(entry: &Path, job: &Job) -> Option<()> {
    let manifest = std::fs::read_to_string(entry.join("manifest")).ok()?;
    if !still_valid(&manifest) {
        return None;
    }
    let stderr = std::fs::read(entry.join("stderr")).ok()?;
    let stored = std::fs::read_to_string(entry.join("outputs")).ok()?;
    std::fs::create_dir_all(&job.out_dir).ok()?;
    for name in stored.lines() {
        // A copy, not a link: Cargo may overwrite outputs in place.
        std::fs::copy(entry.join(name), job.out_dir.join(name)).ok()?;
    }
    std::io::stderr().write_all(&stderr).ok()?;
    // Recently used entries are evicted last.
    let _ = std::fs::File::options().append(true).open(entry.join("manifest")).and_then(|f| f.set_modified(SystemTime::now()));
    Some(())
}

fn cached(rustc: &OsStr, args: &[OsString], job: &Job) -> ExitCode {
    let (Some(root), Some(key)) = (cache_dir(), key(rustc, args, job)) else {
        return pass_through(rustc, args);
    };
    let entry = root.join("entries").join(&key);
    if restore(&entry, job).is_some() {
        record(&root, "hit");
        return ExitCode::SUCCESS;
    }
    let started = SystemTime::now();
    let mut child = match Command::new(rustc).args(args).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(_) => return pass_through(rustc, args),
    };
    // Forwarded as it arrives: Cargo starts dependents on the metadata notice.
    let mut captured = Vec::new();
    if let Some(pipe) = child.stderr.take() {
        let mut pipe = BufReader::new(pipe);
        let mut line = Vec::new();
        while pipe.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            let _ = std::io::stderr().write_all(&line);
            captured.append(&mut line);
        }
    }
    let status = match child.wait() {
        Ok(s) => s,
        Err(_) => return ExitCode::FAILURE,
    };
    if status.success() {
        record(&root, "miss");
        if store(&root, &entry, job, &captured, started).is_none() {
            record(&root, "unstored");
        }
    }
    ExitCode::from(status.code().map_or(1, |c| c as u8))
}

fn store(root: &Path, entry: &Path, job: &Job, stderr: &[u8], started: SystemTime) -> Option<()> {
    let dep_info = std::fs::read_to_string(job.out_dir.join(format!("{}{}.d", job.name, job.extra))).ok()?;
    let (inputs, _) = parse_dep_info(&dep_info);
    // A source edited while compiling would be recorded with the wrong output.
    let edited = inputs.iter().any(|f| std::fs::metadata(f).and_then(|m| m.modified()).map_or(true, |m| m >= started));
    // Build scripts write generated sources before rustc starts, so this only
    // rejects real edits.
    if edited {
        return None;
    }
    let manifest = manifest(&dep_info)?;
    let staging = root.join("staging").join(format!("{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).ok()?;
    let mut outputs = String::new();
    for name in job.outputs() {
        let from = job.out_dir.join(&name);
        // Only what this run wrote: a stale file from another profile is not ours.
        let fresh = std::fs::metadata(&from).and_then(|m| m.modified()).is_ok_and(|m| m >= started);
        if fresh {
            std::fs::copy(&from, staging.join(&name)).ok()?;
            outputs.push_str(&name);
            outputs.push('\n');
        }
    }
    std::fs::write(staging.join("outputs"), outputs).ok()?;
    std::fs::write(staging.join("stderr"), stderr).ok()?;
    std::fs::write(staging.join("manifest"), manifest).ok()?;
    std::fs::create_dir_all(entry.parent()?).ok()?;
    let _ = std::fs::remove_dir_all(entry);
    let stored = std::fs::rename(&staging, entry).ok();
    if stored.is_none() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    // Measuring the cache reads every entry, so do it only now and then.
    if entry.file_name()?.to_str()?.starts_with('0') {
        evict(root);
    }
    stored
}

/// (last use, bytes, path) of each entry.
fn entries(root: &Path) -> Vec<(SystemTime, u64, PathBuf)> {
    let Ok(dir) = std::fs::read_dir(root.join("entries")) else { return Vec::new() };
    dir.filter_map(Result::ok)
        .filter_map(|e| {
            let path = e.path();
            let used = std::fs::metadata(path.join("manifest")).ok()?.modified().ok()?;
            let size = std::fs::read_dir(&path).ok()?.filter_map(|f| f.ok()?.metadata().ok()).map(|m| m.len()).sum();
            Some((used, size, path))
        })
        .collect()
}

fn evict(root: &Path) {
    let limit = std::env::var("RUSTCACHE_MAX_GB").ok().and_then(|v| v.parse::<u64>().ok()).map_or(DEFAULT_LIMIT, |g| g << 30);
    let mut all = entries(root);
    let mut total: u64 = all.iter().map(|e| e.1).sum();
    all.sort();
    for (_, size, path) in all {
        if total <= limit {
            break;
        }
        if std::fs::remove_dir_all(path).is_ok() {
            total -= size;
        }
    }
}

fn record(root: &Path, what: &str) {
    let _ = std::fs::create_dir_all(root);
    // Short appends from parallel compilers do not interleave.
    if let Ok(mut f) = std::fs::File::options().create(true).append(true).open(root.join("log")) {
        let _ = f.write_all(format!("{what}\n").as_bytes());
    }
}

fn stats() -> ExitCode {
    let Some(root) = cache_dir() else { return ExitCode::FAILURE };
    let log = std::fs::read_to_string(root.join("log")).unwrap_or_default();
    let count = |w: &str| log.lines().filter(|l| *l == w).count();
    let all = entries(&root);
    println!("directory  {}", root.display());
    println!("hits       {}", count("hit"));
    println!("misses     {}", count("miss"));
    println!("unstored   {}", count("unstored"));
    println!("entries    {}", all.len());
    println!("size       {} MiB", all.iter().map(|e| e.1).sum::<u64>() >> 20);
    ExitCode::SUCCESS
}

fn clear() -> ExitCode {
    let Some(root) = cache_dir() else { return ExitCode::FAILURE };
    // Only what rustcache made, in case RUSTCACHE_DIR points somewhere shared.
    let _ = std::fs::remove_dir_all(root.join("entries"));
    let _ = std::fs::remove_dir_all(root.join("staging"));
    let _ = std::fs::remove_file(root.join("log"));
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<OsString> {
        s.split_whitespace().map(OsString::from).collect()
    }

    #[test]
    fn caches_only_plain_libraries() {
        let lib = "--crate-name a --crate-type lib --emit=dep-info,metadata,link -C extra-filename=-ff --out-dir /o --extern b=/o/libb.rlib";
        let job = Job::parse(&args(lib)).unwrap();
        assert_eq!((job.name.as_str(), job.extra.as_str()), ("a", "-ff"));
        assert_eq!(job.externs, [PathBuf::from("/o/libb.rlib")]);
        assert!(Job::parse(&args(&lib.replace("--crate-type lib", "--crate-type bin"))).is_none());
        assert!(Job::parse(&args(&format!("{lib} -C incremental=/i"))).is_none());
        assert!(Job::parse(&args(&format!("{lib} -Cincremental=/i"))).is_none());
        assert!(Job::parse(&args(&format!("{lib} -l static=z"))).is_none());
        assert!(Job::parse(&args("-vV")).is_none());
    }

    #[test]
    fn dep_info_lists_sources_and_variables() {
        let text = "/o/a.d: src/lib.rs src/a\\ b.rs\n\nsrc/lib.rs:\nsrc/a\\ b.rs:\n\n# env-dep:X=1\\n2\n# env-dep:Y\n";
        let (files, vars) = parse_dep_info(text);
        assert_eq!(files, ["src/lib.rs", "src/a b.rs"]);
        assert_eq!(vars, [("X".to_owned(), Some("1\n2".to_owned())), ("Y".to_owned(), None)]);
    }

    #[test]
    fn a_changed_source_invalidates() {
        let file = std::env::temp_dir().join(format!("rustcache-test-{}", std::process::id()));
        std::fs::write(&file, "one").unwrap();
        let m = manifest(&format!("{}:\n", file.display())).unwrap();
        assert!(still_valid(&m));
        std::fs::write(&file, "two").unwrap();
        assert!(!still_valid(&m));
        std::fs::remove_file(file).unwrap();
    }
}
