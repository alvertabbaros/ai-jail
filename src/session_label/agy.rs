//! Antigravity CLI (AGY) session identity and title adapter.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

use super::{
    activate_session_id, active_session_id, file_len, looks_like_uuid, process,
    provider_home, sanitize_title, source_offset, store_session,
    store_source_offset, stored_project,
};

const FD_RESCAN_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct AgyCache {
    log_path: Option<PathBuf>,
    log_len: u64,
    log_modified: Option<SystemTime>,
    last_fd_scan: Option<Instant>,
    history_stamp: Option<(u64, Option<SystemTime>)>,
    history_session_id: Option<String>,
}

static CACHE: Mutex<AgyCache> = Mutex::new(AgyCache {
    log_path: None,
    log_len: 0,
    log_modified: None,
    last_fd_scan: None,
    history_stamp: None,
    history_session_id: None,
});

pub(super) fn reset() {
    if let Ok(mut cache) = CACHE.lock() {
        *cache = AgyCache::default();
    }
}

pub(super) fn setup(project_dir: &Path, command: &[String]) {
    reset();
    if let Some(session_id) = conversation_id(command) {
        activate_session_id(session_id);
        let _ = refresh();
    } else if continues(command)
        && let Some(session_id) = last_conversation(project_dir)
    {
        activate_session_id(&session_id);
        let _ = refresh();
    } else {
        store_source_offset(file_len(
            home().map(|home| home.join("history.jsonl")),
        ));
    }
}

pub(super) fn refresh() -> bool {
    let Some(home) = home() else {
        return false;
    };
    let mut changed = false;
    if let Some(session_id) = active_conversation_id(&home) {
        changed |= activate_session_id(&session_id);
    }

    let history_path = home.join("history.jsonl");
    let Ok(meta) = std::fs::metadata(&history_path) else {
        return changed;
    };
    let stamp = (meta.len(), meta.modified().ok());
    let current_session = active_session_id();
    if !changed
        && let Ok(cache) = CACHE.lock()
        && cache.history_stamp == Some(stamp)
        && cache.history_session_id == current_session
    {
        return false;
    }

    let Ok(history) = std::fs::read_to_string(&history_path) else {
        return changed;
    };
    if let Ok(mut cache) = CACHE.lock() {
        cache.history_stamp = Some(stamp);
        cache.history_session_id = current_session.clone();
    }

    let session_id = if let Some(session_id) = current_session {
        session_id
    } else {
        let Some(project) = stored_project() else {
            return changed;
        };
        let offset = source_offset().min(history.len());
        let Some((session_id, name)) =
            latest_rename(&history[offset..], None, Some(&project))
        else {
            return changed;
        };
        changed |= activate_session_id(&session_id);
        if let Ok(mut cache) = CACHE.lock() {
            cache.history_session_id = Some(session_id);
        }
        return changed | store_session(&sanitize_title(name.as_bytes()));
    };

    let Some(name) = name_from_history(&history, &session_id) else {
        return changed;
    };
    changed | store_session(&sanitize_title(name.as_bytes()))
}

fn home() -> Option<PathBuf> {
    provider_home(".gemini/antigravity-cli")
}

fn conversation_id(command: &[String]) -> Option<&str> {
    for (index, argument) in command.iter().enumerate() {
        if argument == "--conversation" {
            return command.get(index + 1).map(String::as_str);
        }
        if let Some(value) = argument.strip_prefix("--conversation=")
            && !value.is_empty()
        {
            return Some(value);
        }
    }
    None
}

fn continues(command: &[String]) -> bool {
    command
        .iter()
        .any(|argument| matches!(argument.as_str(), "--continue" | "-c"))
}

fn last_conversation(project_dir: &Path) -> Option<String> {
    let contents =
        std::fs::read_to_string(home()?.join("cache/last_conversations.json"))
            .ok()?;
    let conversations = serde_json::from_str::<
        serde_json::Map<String, serde_json::Value>,
    >(&contents)
    .ok()?;
    conversations
        .get(project_dir.to_str()?)
        .and_then(|value| value.as_str())
        .map(str::to_string)
}

fn active_conversation_id(home: &Path) -> Option<String> {
    let now = Instant::now();
    let cached_path = CACHE.lock().ok().and_then(|cache| {
        let fresh = cache.last_fd_scan.is_some_and(|t| {
            now.saturating_duration_since(t) < FD_RESCAN_INTERVAL
        });
        fresh.then(|| cache.log_path.clone()).flatten()
    });

    let path = if let Some(path) = cached_path
        && path.exists()
    {
        path
    } else {
        let log_dir = home.join("log");
        let found = process::open_files()
            .into_iter()
            .filter(|file| {
                file.path.parent() == Some(log_dir.as_path())
                    && file.path.extension().and_then(|value| value.to_str())
                        == Some("log")
            })
            .max_by_key(|file| file.fd)
            .map(|file| file.path);
        if let Ok(mut cache) = CACHE.lock() {
            cache.last_fd_scan = Some(now);
            if cache.log_path != found {
                cache.log_path = found.clone();
                cache.log_len = 0;
                cache.log_modified = None;
            }
        }
        found?
    };

    let meta = std::fs::metadata(&path).ok()?;
    let len = meta.len();
    let modified = meta.modified().ok();
    let prev_len = {
        let cache = CACHE.lock().ok()?;
        if cache.log_path.as_deref() == Some(path.as_path())
            && cache.log_len == len
            && cache.log_modified == modified
        {
            return None;
        }
        if cache.log_path.as_deref() == Some(path.as_path())
            && len > cache.log_len
        {
            // Back up slightly so a marker split across flushes still matches.
            cache.log_len.saturating_sub(128)
        } else {
            0
        }
    };

    let contents = read_tail_string(&path, prev_len)?;
    if let Ok(mut cache) = CACHE.lock() {
        cache.log_path = Some(path);
        cache.log_len = len;
        cache.log_modified = modified;
    }
    conversation_from_log(&contents)
}

fn read_tail_string(path: &Path, offset: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    if offset > 0 {
        file.seek(SeekFrom::Start(offset)).ok()?;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn conversation_from_log(contents: &str) -> Option<String> {
    const MARKER: &str = "Streaming conversation ";
    contents.lines().rev().find_map(|line| {
        let (_, suffix) = line.split_once(MARKER)?;
        let id = suffix.split_whitespace().next()?;
        looks_like_uuid(id).then(|| id.to_string())
    })
}

fn name_from_history(contents: &str, session_id: &str) -> Option<String> {
    latest_rename(contents, Some(session_id), None).map(|(_, name)| name)
}

fn latest_rename(
    contents: &str,
    session_id: Option<&str>,
    project: Option<&str>,
) -> Option<(String, String)> {
    #[derive(serde::Deserialize)]
    struct Entry {
        display: String,
        workspace: Option<String>,
        #[serde(rename = "conversationId")]
        conversation_id: Option<String>,
    }

    contents
        .lines()
        .filter(|line| line.contains("/rename "))
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
        .filter(|entry| {
            session_id
                .is_none_or(|id| entry.conversation_id.as_deref() == Some(id))
                && project
                    .is_none_or(|path| entry.workspace.as_deref() == Some(path))
        })
        .filter_map(|entry| {
            let name = entry
                .display
                .strip_prefix("/rename ")
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)?;
            Some((entry.conversation_id?, name))
        })
        .next_back()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_uses_latest_rename_for_active_conversation() {
        let history = concat!(
            r#"{"display":"/rename before","conversationId":"agy-1"}"#,
            "\n",
            r#"{"display":"/rename other","conversationId":"agy-2"}"#,
            "\n",
            r#"{"display":"/rename after","conversationId":"agy-1"}"#,
            "\n",
        );
        assert_eq!(
            name_from_history(history, "agy-1").as_deref(),
            Some("after")
        );
    }

    #[test]
    fn new_session_ignores_renames_before_baseline() {
        let before = concat!(
            r#"{"display":"/rename inherited","workspace":"/work","conversationId":"old"}"#,
            "\n",
        );
        let after = concat!(
            r#"{"display":"/rename current","workspace":"/work","conversationId":"new"}"#,
            "\n",
        );
        let history = format!("{before}{after}");
        assert_eq!(
            latest_rename(&history[before.len()..], None, Some("/work")),
            Some(("new".to_string(), "current".to_string()))
        );
    }

    #[test]
    fn parses_latest_conversation_switch_from_log() {
        let log = concat!(
            "Streaming conversation 31e4b9ee-a505-4d67-8ee7-ae15dd66c269\n",
            "unrelated log line\n",
            "Streaming conversation 403fe65c-94e2-489e-95b2-06c7969bf54d\n",
        );
        assert_eq!(
            conversation_from_log(log).as_deref(),
            Some("403fe65c-94e2-489e-95b2-06c7969bf54d")
        );
    }

    #[test]
    fn read_tail_string_reads_only_appended_slice() {
        let path = std::env::temp_dir()
            .join(format!("ai-jail-agy-tail-test-{}.log", std::process::id()));
        let first =
            "Streaming conversation 31e4b9ee-a505-4d67-8ee7-ae15dd66c269\n";
        let second =
            "Streaming conversation 403fe65c-94e2-489e-95b2-06c7969bf54d\n";
        std::fs::write(&path, format!("{first}{second}")).unwrap();
        let tail = read_tail_string(&path, first.len() as u64).unwrap();
        assert_eq!(tail, second);
        assert_eq!(
            conversation_from_log(&tail).as_deref(),
            Some("403fe65c-94e2-489e-95b2-06c7969bf54d")
        );
        let _ = std::fs::remove_file(path);
    }
}
