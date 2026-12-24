//! Read what the next Poise needs into memory while the old one still draws. The picture stands
//! still from the end of the old Poise to the first frame of the new one, and on a busy disk most
//! of that time went to reading its program, Mesa and the shader cache (3.0 s instead of 0.4 s).
//!
//! `poise-host ctl` does this before it asks for a switch, not the host: the host must not wait for
//! a disk, and a restart after a crash waits for nothing.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

/// A switch waits no longer than this for the disk.
pub const LIMIT: Duration = Duration::from_secs(3);

const READERS: usize = 4;

/// The files that the running Poise `pid` has mapped (Mesa loads its drivers while it runs, so
/// the program itself does not name them) and the `program` of the next one. The smallest come
/// first: they cost the most time for each byte.
#[must_use]
pub fn files(pid: i32, program: &str) -> Vec<PathBuf> {
    let maps = fs::read(format!("/proc/{pid}/maps")).unwrap_or_default();
    let mut files = mapped(&String::from_utf8_lossy(&maps));
    if let Ok(program) = fs::canonicalize(program) {
        files.extend(wrapped(&program));
        files.push(program);
    }
    files.sort_unstable();
    files.dedup();
    let mut sized: Vec<(u64, PathBuf)> = files
        .into_iter()
        .filter_map(|path| {
            // Reading a device or a pipe could wait for ever.
            let meta = fs::metadata(&path).ok().filter(fs::Metadata::is_file)?;
            Some((meta.len(), path))
        })
        .collect();
    sized.sort_unstable();
    sized.into_iter().map(|(_, path)| path).collect()
}

/// The paths in a `/proc/<pid>/maps`.
fn mapped(maps: &str) -> Vec<PathBuf> {
    maps.lines()
        .filter_map(|line| Some(PathBuf::from(&line[line.find('/')?..])))
        .collect()
}

/// The program that a wrapper script of Nix starts.
fn wrapped(program: &Path) -> Option<PathBuf> {
    let name = program.file_name()?.to_str()?;
    Some(program.with_file_name(format!(".{name}-wrapped")))
}

/// Read `files`, for `limit` at most. Returns whether all were read by then; what is being read
/// goes on.
pub fn read(files: Vec<PathBuf>, limit: Duration) -> bool {
    let files = Arc::new(files);
    let next = Arc::new(AtomicUsize::new(0));
    let (done, all_done) = mpsc::channel::<()>();
    for _ in 0..READERS {
        let (files, next, done) = (files.clone(), next.clone(), done.clone());
        let reader = move || {
            let _done = done;
            while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                let _ = File::open(path).and_then(|mut f| io::copy(&mut f, &mut io::sink()));
            }
        };
        // Without a thread the switch is only slower.
        let _ = std::thread::Builder::new().spawn(reader);
    }
    drop(done);
    // Nobody sends: it ends when the last reader has.
    all_done.recv_timeout(limit) != Err(mpsc::RecvTimeoutError::Timeout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn maps_give_the_paths_once_and_the_smallest_first() {
        let dir = tempfile::tempdir().unwrap();
        let large = dir.path().join("lib large.so");
        let small = dir.path().join("poise");
        fs::write(&large, vec![1; 5000]).unwrap();
        fs::write(&small, b"#!").unwrap();
        let line = |path: &str| format!("7f00-7f10 r-xp 00000000 103:02 1234      {path}\n");
        let maps = [
            line(large.to_str().unwrap()),
            line(large.to_str().unwrap()),
            line("[heap]"),
            "7f20-7f30 rw-p 00000000 00:00 0\n".to_owned(),
        ]
        .concat();
        assert_eq!(mapped(&maps), [large.clone(), large]);
        // This test's own process, which has its program mapped.
        let own = files(std::process::id() as i32, small.to_str().unwrap());
        assert_eq!(own.iter().filter(|p| **p == small).count(), 1);
        assert!(own.contains(&fs::canonicalize("/proc/self/exe").unwrap()));
        assert!(own.iter().all(|p| p.is_file()));
        let sizes: Vec<u64> = own.iter().map(|p| fs::metadata(p).unwrap().len()).collect();
        assert!(sizes.is_sorted());
    }

    #[test]
    fn the_program_behind_a_wrapper_is_read_too() {
        assert_eq!(
            wrapped(Path::new("/store/bin/poise")),
            Some("/store/bin/.poise-wrapped".into())
        );
    }

    #[test]
    fn a_process_that_is_gone_gives_only_the_program() {
        assert_eq!(files(-1, "/no/such/poise"), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_disk_that_does_not_answer_holds_the_switch_only_until_the_limit() {
        // Nothing ever writes to this pipe, so opening it waits.
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        let path = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: `path` is a C string.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let began = Instant::now();
        assert!(!read(vec![pipe.clone()], Duration::from_millis(50)));
        assert!(began.elapsed() < Duration::from_secs(2));
        // It is never in the list either.
        assert!(!files(-1, pipe.to_str().unwrap()).contains(&pipe));
    }

    #[test]
    fn all_files_are_read_and_a_missing_one_is_no_failure() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        fs::write(&file, b"a").unwrap();
        assert!(read(vec![dir.path().join("no"), file], LIMIT));
        assert!(read(Vec::new(), LIMIT));
    }
}
