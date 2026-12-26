//! Provider process discovery scoped to the PTY owned by this ai-jail run.

use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicI32, Ordering},
    },
};

static CHILD_PID: AtomicI32 = AtomicI32::new(-1);
static CHILD_TTY: Mutex<Option<PathBuf>> = Mutex::new(None);

pub(super) struct OpenFile {
    pub(super) fd: i32,
    pub(super) path: PathBuf,
    pub(super) lock_held: Option<bool>,
}

pub(super) fn set_child(pid: i32, tty: Option<&Path>) {
    CHILD_PID.store(pid, Ordering::SeqCst);
    if let Ok(mut stored) = CHILD_TTY.lock() {
        *stored = tty.map(Path::to_path_buf);
    }
}

pub(super) fn reset() {
    CHILD_PID.store(-1, Ordering::SeqCst);
    if let Ok(mut stored) = CHILD_TTY.lock() {
        *stored = None;
    }
}

#[cfg(target_os = "linux")]
pub(super) fn open_files() -> Vec<OpenFile> {
    let mut processes = descendants(CHILD_PID.load(Ordering::SeqCst));
    if processes.is_empty() {
        let tty = CHILD_TTY.lock().ok().and_then(|stored| stored.clone());
        processes = tty.as_deref().map(processes_on_tty).unwrap_or_default();
    }

    processes
        .into_iter()
        .flat_map(|pid| {
            std::fs::read_dir(format!("/proc/{pid}/fd"))
                .into_iter()
                .flatten()
                .flatten()
                .map(move |entry| (pid, entry))
        })
        .filter_map(|(pid, entry)| {
            let fd = entry.file_name().to_str()?.parse::<i32>().ok()?;
            let path = std::fs::read_link(entry.path()).ok()?;
            let lock_held = (path.extension().and_then(|value| value.to_str())
                == Some("lock"))
            .then(|| descriptor_lock_state(pid, fd))
            .flatten();
            Some(OpenFile {
                fd,
                path,
                lock_held,
            })
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
pub(super) fn open_files() -> Vec<OpenFile> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn processes_on_tty(tty: &Path) -> Vec<i32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            std::fs::read_link(format!("/proc/{pid}/fd/0"))
                .is_ok_and(|path| path == tty)
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn descriptor_lock_state(pid: i32, fd: i32) -> Option<bool> {
    std::fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}"))
        .ok()
        .map(|contents| contents.lines().any(|line| line.starts_with("lock:")))
}

#[cfg(target_os = "linux")]
fn descendants(root_pid: i32) -> Vec<i32> {
    let mut pending = vec![root_pid];
    let mut processes = Vec::new();
    while let Some(pid) = pending.pop() {
        if pid <= 0 || processes.contains(&pid) || processes.len() >= 256 {
            continue;
        }
        processes.push(pid);
        // Walk every thread's `children` list, not just `task/{pid}`,
        // because multi-threaded runtimes (such as Go) fork from worker
        // threads.
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            continue;
        };
        for task in tasks.flatten() {
            let children_path = task.path().join("children");
            if let Ok(children) = std::fs::read_to_string(children_path) {
                pending.extend(
                    children
                        .split_whitespace()
                        .filter_map(|value| value.parse::<i32>().ok()),
                );
            }
        }
    }
    processes
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::{fs::OpenOptions, os::fd::AsRawFd};

    use super::descriptor_lock_state;

    #[test]
    fn detects_flock_held_by_descriptor() {
        let path = std::env::temp_dir()
            .join(format!("ai-jail-fd-lock-test-{}", std::process::id()));
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let pid = std::process::id() as i32;
        let fd = file.as_raw_fd();
        assert_eq!(descriptor_lock_state(pid, fd), Some(false));
        assert_eq!(unsafe { nix::libc::flock(fd, nix::libc::LOCK_EX) }, 0);
        assert_eq!(descriptor_lock_state(pid, fd), Some(true));
        assert_eq!(unsafe { nix::libc::flock(fd, nix::libc::LOCK_UN) }, 0);
        drop(file);
        std::fs::remove_file(path).unwrap();
    }
}
