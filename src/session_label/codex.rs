//! Codex session identity and title adapter.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

use super::{
    activate_session_id, active_session_id, file_len, looks_like_uuid, process,
    provider_home, sanitize_title, source_offset, store_session,
    store_source_offset,
};

#[derive(Default)]
struct CodexCache {
    index_stamp: Option<(u64, Option<SystemTime>)>,
    index_session_id: Option<String>,
}

static CACHE: Mutex<CodexCache> = Mutex::new(CodexCache {
    index_stamp: None,
    index_session_id: None,
});

pub(super) fn reset() {
    if let Ok(mut cache) = CACHE.lock() {
        *cache = CodexCache::default();
    }
}

pub(super) fn setup(command: &[String]) {
    reset();
    if let Some(session_id) = resume_id(command) {
        activate_session_id(session_id);
        let _ = refresh();
    } else {
        store_source_offset(file_len(index_path()));
    }
}

pub(super) fn refresh() -> bool {
    let mut changed = false;
    if let Some(session_id) = active_thread_id() {
        changed |= activate_session_id(&session_id);
    }

    let Some(index_path) = index_path() else {
        return changed;
    };
    let Ok(meta) = std::fs::metadata(&index_path) else {
        return changed;
    };
    let stamp = (meta.len(), meta.modified().ok());
    let current_session = active_session_id();
    if !changed
        && let Ok(cache) = CACHE.lock()
        && cache.index_stamp == Some(stamp)
        && cache.index_session_id == current_session
    {
        return false;
    }

    let Ok(contents) = std::fs::read_to_string(&index_path) else {
        return changed;
    };
    if let Ok(mut cache) = CACHE.lock() {
        cache.index_stamp = Some(stamp);
        cache.index_session_id = current_session.clone();
    }

    let session_id = if let Some(session_id) = current_session {
        session_id
    } else {
        let offset = source_offset().min(contents.len());
        let Some((session_id, name)) = latest_entry(&contents[offset..]) else {
            return changed;
        };
        changed |= activate_session_id(&session_id);
        if let Ok(mut cache) = CACHE.lock() {
            cache.index_session_id = Some(session_id);
        }
        return changed | store_session(&sanitize_title(name.as_bytes()));
    };

    let Some(name) = name_from_index(&contents, &session_id) else {
        return changed;
    };
    changed | store_session(&sanitize_title(name.as_bytes()))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| provider_home(".codex"))
}

fn index_path() -> Option<PathBuf> {
    home().map(|home| home.join("session_index.jsonl"))
}

fn resume_id(command: &[String]) -> Option<&str> {
    let resume_index =
        command.iter().position(|argument| argument == "resume")?;
    command
        .get(resume_index + 1)
        .map(String::as_str)
        .filter(|value| !value.starts_with('-'))
}

fn active_thread_id() -> Option<String> {
    let home = home()?;
    let files = process::open_files();
    active_thread_from_files(&files, &home)
}

fn active_thread_from_files(
    files: &[process::OpenFile],
    home: &Path,
) -> Option<String> {
    let locks = home.join("thread-writer-locks");
    let writer_locks: Vec<_> = files
        .iter()
        .filter(|file| file.path.parent() == Some(locks.as_path()))
        .filter_map(|file| {
            let id = file.path.file_stem()?.to_str()?;
            looks_like_uuid(id).then_some((file, id))
        })
        .collect();

    let held_ids: Vec<_> = writer_locks
        .iter()
        .filter(|(file, _)| file.lock_held == Some(true))
        .map(|(_, id)| *id)
        .fold(Vec::new(), |mut ids, id| {
            if !ids.contains(&id) {
                ids.push(id);
            }
            ids
        });

    if held_ids.len() == 1 {
        return Some(held_ids[0].to_string());
    }

    if held_ids.len() > 1 {
        // Codex can keep several resumed threads alive at once, including
        // their MCP state.  The FD order describes neither the selected
        // thread nor the resume order.  Shell snapshots do: each resume
        // creates a snapshot whose filename contains the thread ID and a
        // monotonic nanosecond timestamp.
        return latest_snapshot_thread_id(home, &held_ids);
    }

    // An open-but-unlocked writer file is the transition window between
    // sessions. Keep the current label until Codex acquires the next lock;
    // an older rollout may still be open and must not win here.
    if !writer_locks.is_empty() {
        return None;
    }

    // Compatibility fallback when fdinfo lock state is unavailable.
    files
        .iter()
        .filter_map(|file| {
            rollout_thread_id(&file.path, home).map(|id| (file.fd, id))
        })
        .max_by_key(|(fd, _)| *fd)
        .map(|(_, id)| id)
}

fn latest_snapshot_thread_id(
    home: &Path,
    candidates: &[&str],
) -> Option<String> {
    let entries = std::fs::read_dir(home.join("shell_snapshots")).ok()?;
    let names = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok());
    latest_snapshot_thread_id_from_names(names, candidates)
}

fn latest_snapshot_thread_id_from_names<I>(
    names: I,
    candidates: &[&str],
) -> Option<String>
where
    I: IntoIterator<Item = String>,
{
    names
        .into_iter()
        .filter_map(|name| {
            let (id, epoch) = snapshot_identity(&name)?;
            candidates.contains(&id).then_some((epoch, id.to_string()))
        })
        .max_by(|(left_epoch, left_id), (right_epoch, right_id)| {
            left_epoch
                .cmp(right_epoch)
                .then_with(|| left_id.cmp(right_id))
        })
        .map(|(_, id)| id)
}

fn snapshot_identity(name: &str) -> Option<(&str, u128)> {
    let (id, suffix) = name.split_once('.')?;
    if !looks_like_uuid(id) {
        return None;
    }

    let epoch = suffix
        .strip_suffix(".sh")
        .or_else(|| suffix.strip_suffix(".ps1"))
        .unwrap_or(suffix);
    let epoch = epoch.strip_prefix("tmp-").unwrap_or(epoch);
    Some((id, epoch.parse().ok()?))
}

fn rollout_thread_id(path: &Path, home: &Path) -> Option<String> {
    if !path.starts_with(home.join("sessions")) {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let start = stem.len().checked_sub(36)?;
    let id = &stem[start..];
    looks_like_uuid(id).then(|| id.to_string())
}

fn latest_entry(contents: &str) -> Option<(String, String)> {
    #[derive(serde::Deserialize)]
    struct Entry {
        id: String,
        thread_name: Option<String>,
    }

    contents
        .lines()
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
        .filter_map(|entry| {
            entry
                .thread_name
                .filter(|name| !name.trim().is_empty())
                .map(|name| (entry.id, name))
        })
        .next_back()
}

fn name_from_index(contents: &str, session_id: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Entry {
        id: String,
        thread_name: Option<String>,
    }

    contents
        .lines()
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
        .filter(|entry| entry.id == session_id)
        .filter_map(|entry| entry.thread_name)
        .next_back()
        .filter(|name| !name.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_uses_latest_name_for_repeated_id() {
        let contents = concat!(
            r#"{"id":"thread-1","thread_name":"old"}"#,
            "\n",
            r#"{"id":"thread-2","thread_name":"other"}"#,
            "\n",
            r#"{"id":"thread-1","thread_name":"current"}"#,
            "\n",
        );
        assert_eq!(
            name_from_index(contents, "thread-1").as_deref(),
            Some("current")
        );
    }

    #[test]
    fn new_session_uses_only_entries_after_baseline() {
        let before = r#"{"id":"old","thread_name":"old name"}
"#;
        let after = r#"{"id":"new","thread_name":"new name"}
"#;
        let contents = format!("{before}{after}");
        assert_eq!(
            latest_entry(&contents[before.len()..]),
            Some(("new".to_string(), "new name".to_string()))
        );
    }

    #[test]
    fn extracts_thread_id_from_rollout_path() {
        let home = Path::new("/home/test/.codex");
        let path = Path::new(
            "/home/test/.codex/sessions/2026/08/26/rollout-2026-08-26T14-17-40-01a03f13-da3c-75c0-a8c5-431b1b9c5faf.jsonl",
        );
        assert_eq!(
            rollout_thread_id(path, home).as_deref(),
            Some("01a03f13-da3c-75c0-a8c5-431b1b9c5faf")
        );
    }

    #[test]
    fn held_writer_lock_wins_over_stale_rollout() {
        let home = Path::new("/home/test/.codex");
        let files = vec![
            process::OpenFile {
                fd: 61,
                path: home.join(
                    "thread-writer-locks/01a03f13-da3c-75c0-a8c5-431b1b9c5faf.lock",
                ),
                lock_held: Some(true),
            },
            process::OpenFile {
                fd: 70,
                path: home.join(
                    "sessions/2026/08/26/rollout-2026-08-26T16-00-00-01a03f65-4f87-7341-bf0a-ab5ad9230237.jsonl",
                ),
                lock_held: Some(false),
            },
        ];
        assert_eq!(
            active_thread_from_files(&files, home).as_deref(),
            Some("01a03f13-da3c-75c0-a8c5-431b1b9c5faf")
        );
    }

    #[test]
    fn newest_snapshot_identifies_selected_thread_among_held_locks() {
        let old = "01a03f13-da3c-75c0-a8c5-431b1b9c5faf";
        let selected = "01a03f65-4f87-7341-bf0a-ab5ad9230237";
        let unrelated = "01a03f72-1d42-7a6e-9c2a-7f6e5d4c3b2a";
        let names = vec![
            format!("{old}.1787774897437720648.sh"),
            format!("{selected}.1787774949537369755.sh"),
            format!("{unrelated}.9999999999999999999.sh"),
            format!("{selected}.tmp-1787774949537369700"),
        ];

        assert_eq!(
            latest_snapshot_thread_id_from_names(names, &[old, selected],)
                .as_deref(),
            Some(selected)
        );
    }

    #[test]
    fn active_thread_uses_newest_snapshot_for_multiple_held_locks() {
        let old = "01a03f13-da3c-75c0-a8c5-431b1b9c5faf";
        let selected = "01a03f65-4f87-7341-bf0a-ab5ad9230237";
        let home = std::env::temp_dir().join(format!(
            "ai-jail-codex-snapshot-test-{}-{}",
            std::process::id(),
            1787774949537369755_u128,
        ));
        let snapshots = home.join("shell_snapshots");
        std::fs::create_dir_all(&snapshots).unwrap();
        std::fs::write(
            snapshots.join(format!("{old}.1787774897437720648.sh")),
            [],
        )
        .unwrap();
        std::fs::write(
            snapshots.join(format!("{selected}.1787774949537369755.sh")),
            [],
        )
        .unwrap();

        let files = vec![
            process::OpenFile {
                fd: 90,
                path: home.join(format!("thread-writer-locks/{old}.lock")),
                lock_held: Some(true),
            },
            process::OpenFile {
                fd: 61,
                path: home.join(format!("thread-writer-locks/{selected}.lock")),
                lock_held: Some(true),
            },
        ];
        let actual = active_thread_from_files(&files, &home);
        std::fs::remove_dir_all(&home).unwrap();

        assert_eq!(actual.as_deref(), Some(selected));
    }

    #[test]
    fn parses_final_and_temporary_snapshot_names() {
        let id = "01a03f65-4f87-7341-bf0a-ab5ad9230237";
        assert_eq!(
            snapshot_identity(&format!("{id}.1787774949537369755.sh")),
            Some((id, 1787774949537369755))
        );
        assert_eq!(
            snapshot_identity(&format!("{id}.tmp-1787774949537369700")),
            Some((id, 1787774949537369700))
        );
    }

    #[test]
    fn ignores_snapshots_for_other_processes() {
        let selected = "01a03f65-4f87-7341-bf0a-ab5ad9230237";
        let unrelated = "01a03f72-1d42-7a6e-9c2a-7f6e5d4c3b2a";
        let names = vec![format!("{unrelated}.9999999999999999999.sh")];

        assert_eq!(
            latest_snapshot_thread_id_from_names(names, &[selected]),
            None
        );
    }

    #[test]
    fn multiple_held_locks_without_snapshot_do_not_choose_by_fd() {
        let home = Path::new("/home/test/.codex");
        let old = "01a03f13-da3c-75c0-a8c5-431b1b9c5faf";
        let selected = "01a03f65-4f87-7341-bf0a-ab5ad9230237";
        let files = vec![
            process::OpenFile {
                fd: 90,
                path: home.join(format!("thread-writer-locks/{old}.lock")),
                lock_held: Some(true),
            },
            process::OpenFile {
                fd: 61,
                path: home.join(format!("thread-writer-locks/{selected}.lock")),
                lock_held: Some(true),
            },
        ];

        assert_eq!(active_thread_from_files(&files, home), None);
    }

    #[test]
    fn unlocked_writer_lock_suppresses_stale_rollout_during_switch() {
        let home = Path::new("/home/test/.codex");
        let files = vec![
            process::OpenFile {
                fd: 61,
                path: home.join(
                    "thread-writer-locks/01a03f13-da3c-75c0-a8c5-431b1b9c5faf.lock",
                ),
                lock_held: Some(false),
            },
            process::OpenFile {
                fd: 70,
                path: home.join(
                    "sessions/2026/08/26/rollout-2026-08-26T16-00-00-01a03f65-4f87-7341-bf0a-ab5ad9230237.jsonl",
                ),
                lock_held: Some(false),
            },
        ];
        assert_eq!(active_thread_from_files(&files, home), None);
    }

    #[test]
    fn rollout_is_fallback_when_lock_state_is_unavailable() {
        let home = Path::new("/home/test/.codex");
        let files = vec![process::OpenFile {
            fd: 63,
            path: home.join(
                "sessions/2026/08/26/rollout-2026-08-26T16-00-00-01a03f65-4f87-7341-bf0a-ab5ad9230237.jsonl",
            ),
            lock_held: None,
        }];
        assert_eq!(
            active_thread_from_files(&files, home).as_deref(),
            Some("01a03f65-4f87-7341-bf0a-ab5ad9230237")
        );
    }

    #[test]
    fn malformed_or_empty_names_are_ignored() {
        let contents = concat!(
            "not json\n",
            r#"{"id":"thread-1","thread_name":"  "}"#,
            "\n",
            r#"{"id":"thread-2"}"#,
            "\n",
        );
        assert_eq!(name_from_index(contents, "thread-1"), None);
        assert_eq!(name_from_index(contents, "thread-2"), None);
    }
}
