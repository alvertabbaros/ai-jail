//! Shared status-bar labels and provider dispatch.
//!
//! Provider-specific session discovery lives in `session_label/{provider}.rs`.
//! This proxy owns only shared state, OSC routing, and rendering.

mod agy;
mod claude;
mod codex;
mod process;
mod view;

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU8, AtomicUsize, Ordering},
};

const AGENT_NONE: u8 = 0;
const AGENT_CLAUDE: u8 = 1;
const AGENT_CODEX: u8 = 2;
const AGENT_AGY: u8 = 3;

const MAX_SESSION: usize = 256;
static mut SESSION_BUF: [u8; MAX_SESSION] = [0u8; MAX_SESSION];
static SESSION_LEN: AtomicUsize = AtomicUsize::new(0);

const MAX_SESSION_ID: usize = 128;
static mut SESSION_ID_BUF: [u8; MAX_SESSION_ID] = [0u8; MAX_SESSION_ID];
static SESSION_ID_LEN: AtomicUsize = AtomicUsize::new(0);
static SESSION_ID_ACTIVE: AtomicU8 = AtomicU8::new(0);
static SOURCE_OFFSET: AtomicUsize = AtomicUsize::new(0);

const MAX_PROJECT: usize = 4096;
static mut PROJECT_BUF: [u8; MAX_PROJECT] = [0u8; MAX_PROJECT];
static PROJECT_LEN: AtomicUsize = AtomicUsize::new(0);

static AGENT: AtomicU8 = AtomicU8::new(AGENT_NONE);

pub(crate) fn reserved_rows(status_bar: bool) -> u16 {
    if status_bar {
        1 + u16::from(session_enabled())
    } else {
        0
    }
}

pub(crate) fn setup(project_dir: &Path, command: &[String]) {
    let agent = crate::command::effective_name(command);
    AGENT.store(agent_code(agent), Ordering::SeqCst);
    SESSION_LEN.store(0, Ordering::SeqCst);
    SESSION_ID_LEN.store(0, Ordering::SeqCst);
    SESSION_ID_ACTIVE.store(0, Ordering::SeqCst);
    SOURCE_OFFSET.store(0, Ordering::SeqCst);
    PROJECT_LEN.store(0, Ordering::SeqCst);
    store_project(project_dir);

    match AGENT.load(Ordering::SeqCst) {
        AGENT_CODEX => codex::setup(command),
        AGENT_AGY => agy::setup(project_dir, command),
        _ => {}
    }

    view::setup_host();
}

pub(crate) fn reset() {
    AGENT.store(AGENT_NONE, Ordering::SeqCst);
    SESSION_LEN.store(0, Ordering::SeqCst);
    SESSION_ID_LEN.store(0, Ordering::SeqCst);
    SESSION_ID_ACTIVE.store(0, Ordering::SeqCst);
    SOURCE_OFFSET.store(0, Ordering::SeqCst);
    PROJECT_LEN.store(0, Ordering::SeqCst);
    agy::reset();
    codex::reset();
    process::reset();
    view::reset();
}

pub(crate) fn set_child_process(pid: i32, tty: Option<&Path>) {
    process::set_child(pid, tty);
}

pub(crate) fn session_enabled() -> bool {
    AGENT.load(Ordering::SeqCst) != AGENT_NONE
}

fn agent_code(agent: Option<&str>) -> u8 {
    match agent {
        Some("claude") | Some("claude-code") => AGENT_CLAUDE,
        Some("codex") => AGENT_CODEX,
        Some("agy") | Some("antigravity") | Some("antigravity-cli") => {
            AGENT_AGY
        }
        _ => AGENT_NONE,
    }
}

fn agent_label() -> &'static [u8] {
    match AGENT.load(Ordering::SeqCst) {
        AGENT_CLAUDE => b"CLAUDE",
        AGENT_CODEX => b"CODEX",
        AGENT_AGY => b"AGY",
        _ => b"",
    }
}

pub(crate) fn refresh() -> bool {
    match AGENT.load(Ordering::SeqCst) {
        AGENT_CODEX => codex::refresh(),
        AGENT_AGY => agy::refresh(),
        _ => false,
    }
}

pub(super) fn provider_home(relative: &str) -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| Path::new(&home).join(relative))
}

pub(super) fn file_len(path: Option<PathBuf>) -> usize {
    path.and_then(|path| std::fs::metadata(path).ok())
        .map(|metadata| metadata.len() as usize)
        .unwrap_or(0)
}

pub(super) fn store_source_offset(offset: usize) {
    SOURCE_OFFSET.store(offset, Ordering::SeqCst);
}

pub(super) fn source_offset() -> usize {
    SOURCE_OFFSET.load(Ordering::SeqCst)
}

fn store_session_id(bytes: &[u8]) {
    let len = bytes.len().min(MAX_SESSION_ID);
    unsafe {
        SESSION_ID_BUF[..len].copy_from_slice(&bytes[..len]);
    }
    SESSION_ID_LEN.store(len, Ordering::SeqCst);
}

pub(super) fn activate_session_id(session_id: &str) -> bool {
    let bytes = session_id.as_bytes();
    let len = bytes.len().min(MAX_SESSION_ID);
    let changed = SESSION_ID_ACTIVE.load(Ordering::SeqCst) == 0
        || SESSION_ID_LEN.load(Ordering::SeqCst) != len
        || unsafe { &SESSION_ID_BUF[..len] } != &bytes[..len];
    if !changed {
        return false;
    }
    store_session_id(bytes);
    SESSION_ID_ACTIVE.store(1, Ordering::SeqCst);
    clear_session();
    true
}

pub(super) fn active_session_id() -> Option<String> {
    if SESSION_ID_ACTIVE.load(Ordering::SeqCst) == 0 {
        return None;
    }
    let len = SESSION_ID_LEN.load(Ordering::SeqCst);
    let bytes = unsafe { &SESSION_ID_BUF[..len] };
    std::str::from_utf8(bytes).ok().map(str::to_string)
}

fn store_project(project_dir: &Path) {
    use std::os::unix::ffi::OsStrExt;

    let bytes = project_dir.as_os_str().as_bytes();
    let len = bytes.len().min(MAX_PROJECT);
    unsafe {
        PROJECT_BUF[..len].copy_from_slice(&bytes[..len]);
    }
    PROJECT_LEN.store(len, Ordering::SeqCst);
}

pub(super) fn stored_project() -> Option<String> {
    let len = PROJECT_LEN.load(Ordering::SeqCst);
    let bytes = unsafe { &PROJECT_BUF[..len] };
    std::str::from_utf8(bytes).ok().map(str::to_string)
}

pub(super) fn looks_like_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

pub(crate) fn observe_osc(sequence: &[u8]) -> bool {
    if AGENT.load(Ordering::SeqCst) != AGENT_CLAUDE {
        return false;
    }
    let Some(body) = sequence.strip_prefix(b"\x1b]") else {
        return false;
    };
    let body = if let Some(body) = body.strip_suffix(b"\x07") {
        body
    } else if let Some(body) = body.strip_suffix(b"\x1b\\") {
        body
    } else {
        return false;
    };
    let Some(separator) = body.iter().position(|&byte| byte == b';') else {
        return false;
    };
    if !matches!(&body[..separator], b"0" | b"1" | b"2") {
        return false;
    }
    claude::observe_title(&body[separator + 1..])
}

pub(super) fn clear_session() -> bool {
    SESSION_LEN.swap(0, Ordering::SeqCst) != 0
}

pub(super) fn store_session(session: &str) -> bool {
    let bytes = session.as_bytes();
    let len = utf8_prefix_len(bytes, MAX_SESSION);
    let changed = SESSION_LEN.load(Ordering::SeqCst) != len
        || unsafe { &SESSION_BUF[..len] } != &bytes[..len];
    if changed {
        unsafe {
            SESSION_BUF[..len].copy_from_slice(&bytes[..len]);
        }
        SESSION_LEN.store(len, Ordering::SeqCst);
    }
    changed
}

pub(super) fn sanitize_title(bytes: &[u8]) -> String {
    let decoded = String::from_utf8_lossy(bytes);
    let safe = crate::output::escape_control_bytes(&decoded);
    safe.chars()
        .map(|ch| match ch {
            '\n' | '\r' | '\t' => ' ',
            ch => ch,
        })
        .collect()
}

fn utf8_prefix_len(bytes: &[u8], limit: usize) -> usize {
    let mut len = bytes.len().min(limit);
    while len > 0 && std::str::from_utf8(&bytes[..len]).is_err() {
        len -= 1;
    }
    len
}

pub(crate) fn format_host_badge(
    left_budget: usize,
    style: &[u8],
    output: &mut [u8],
) -> (usize, usize) {
    view::format_host_badge(left_budget, style, output)
}

pub(crate) fn format_session_row(
    row: u16,
    cols: u16,
    style: &[u8],
    output: &mut [u8],
) -> usize {
    if !session_enabled() {
        return 0;
    }

    let agent = agent_label();
    let session_len = SESSION_LEN.load(Ordering::SeqCst);
    let session = if session_len == 0 {
        b"UNKNOWN"
    } else {
        unsafe { &SESSION_BUF[..session_len] }
    };
    view::format_session_row(row, cols, style, agent, session, output)
}

#[cfg(test)]
pub(crate) fn set_host_for_test(host: &str) {
    view::set_host(host);
}

#[cfg(test)]
pub(crate) fn set_agent_for_test(agent: Option<&str>) {
    AGENT.store(agent_code(agent), Ordering::SeqCst);
    SESSION_LEN.store(0, Ordering::SeqCst);
    SESSION_ID_LEN.store(0, Ordering::SeqCst);
    SESSION_ID_ACTIVE.store(0, Ordering::SeqCst);
    SOURCE_OFFSET.store(0, Ordering::SeqCst);
    PROJECT_LEN.store(0, Ordering::SeqCst);
    agy::reset();
    codex::reset();
    process::reset();
}

#[cfg(test)]
pub(super) fn active_title_for_test() -> Option<String> {
    let len = SESSION_LEN.load(Ordering::SeqCst);
    (len > 0).then(|| {
        String::from_utf8_lossy(unsafe { &SESSION_BUF[..len] }).to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_supported_agents_and_reserves_second_row() {
        for agent in ["claude", "codex", "agy", "antigravity-cli"] {
            set_agent_for_test(Some(agent));
            assert!(session_enabled(), "{agent} should have a session row");
            assert_eq!(reserved_rows(true), 2);
        }
        set_agent_for_test(Some("bash"));
        assert!(!session_enabled());
        assert_eq!(reserved_rows(true), 1);
    }

    #[test]
    fn title_is_sanitized() {
        let safe = sanitize_title(b"line\n\x1b]52;bad\x07");
        assert!(!safe.as_bytes().contains(&0x1b));
        assert!(!safe.as_bytes().contains(&b'\n'));
    }

    #[test]
    fn session_row_contains_agent_and_title() {
        set_agent_for_test(Some("codex"));
        store_session("OAuth fix");
        let mut output = [0u8; 1024];
        let len = format_session_row(23, 80, b"\x1b[37;40m", &mut output);
        let rendered = &output[..len];
        assert!(rendered.windows(5).any(|window| window == b"CODEX"));
        assert!(rendered.windows(9).any(|window| window == b"OAuth fix"));
        assert!(!rendered.windows(7).any(|window| window == b"sess\xc3\xa3o"));
        assert!(len < 80, "session background must not fill the row");
    }

    #[test]
    fn unnamed_session_uses_unknown() {
        set_agent_for_test(Some("agy"));
        let mut output = [0u8; 1024];
        let len = format_session_row(23, 80, b"\x1b[37;40m", &mut output);
        assert!(output[..len].windows(7).any(|window| window == b"UNKNOWN"));
    }

    #[test]
    fn codex_and_agy_ignore_terminal_titles() {
        set_agent_for_test(Some("codex"));
        assert!(!observe_osc(b"\x1b]2;resistancy\x07"));
        set_agent_for_test(Some("agy"));
        assert!(!observe_osc(b"\x1b]2;previous session\x07"));
    }

    #[test]
    fn switching_session_id_clears_previous_title() {
        activate_session_id("thread-1");
        store_session("old title");
        assert!(activate_session_id("thread-2"));
        assert_eq!(active_session_id().as_deref(), Some("thread-2"));
        assert!(active_title_for_test().is_none());
    }

    #[test]
    fn recognizes_provider_session_ids() {
        assert!(looks_like_uuid("01a03f13-da3c-75c0-a8c5-431b1b9c5faf"));
        assert!(looks_like_uuid("403fe65c-94e2-489e-95b2-06c7969bf54d"));
        assert!(!looks_like_uuid(".coordination"));
        assert!(!looks_like_uuid("session-name"));
    }

    #[test]
    fn host_badge_is_owned_by_proxy() {
        set_host_for_test("rock");
        let mut output = [0u8; 128];
        let (len, visible) = format_host_badge(80, b"\x1b[37;40m", &mut output);
        assert_eq!(visible, 7);
        assert!(output[..len].windows(4).any(|window| window == b"rock"));
    }
}
