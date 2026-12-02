//! Provider/session row and host badge presentation.

use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_HOST: usize = 256;
static mut HOST_BUF: [u8; MAX_HOST] = [0u8; MAX_HOST];
static HOST_LEN: AtomicUsize = AtomicUsize::new(0);

const ELLIPSIS: [u8; 3] = [0xe2, 0x80, 0xa6];
const SESSION_SEPARATOR: &[u8] = b" ";

pub(super) fn setup_host() {
    let host = detect_hostname();
    store_host(&crate::output::escape_control_bytes(&host));
}

pub(super) fn reset() {
    HOST_LEN.store(0, Ordering::SeqCst);
}

pub(super) fn format_host_badge(
    left_budget: usize,
    style: &[u8],
    output: &mut [u8],
) -> (usize, usize) {
    let host_len = HOST_LEN.load(Ordering::SeqCst);
    if host_len == 0 {
        return (0, 0);
    }
    let host = unsafe { &HOST_BUF[..host_len] };
    let host_vis = char_count(host);
    let mut position = 0;

    if left_budget >= host_vis + 5 {
        append(output, &mut position, b"\x1b[1;7m ");
        append(output, &mut position, host);
        append(output, &mut position, b" \x1b[0m");
        append(output, &mut position, style);
        append(output, &mut position, b" ");
        return (position, host_vis + 3);
    }
    if left_budget < 8 {
        return (0, 0);
    }
    let fit = left_budget.saturating_sub(5);
    let fit_host = fit.saturating_sub(1).max(1);
    let host_prefix = char_prefix(host, fit_host.min(host_vis));
    append(output, &mut position, b"\x1b[1;7m ");
    append(output, &mut position, host_prefix);
    append(output, &mut position, &ELLIPSIS);
    append(output, &mut position, b" \x1b[0m");
    append(output, &mut position, style);
    append(output, &mut position, b" ");
    (position, char_count(host_prefix) + 4)
}

pub(super) fn format_session_row(
    row: u16,
    cols: u16,
    style: &[u8],
    agent: &[u8],
    session: &[u8],
    output: &mut [u8],
) -> usize {
    let mut position = 0;
    append(output, &mut position, b"\x1b[");
    position += write_u16(row, &mut output[position..]);
    append(output, &mut position, b";1H\x1b[0m\x1b[2K");
    append(output, &mut position, style);

    append(output, &mut position, b"\x1b[1;7m ");
    append(output, &mut position, agent);
    append(output, &mut position, b" \x1b[0m");
    append(output, &mut position, style);
    append(output, &mut position, SESSION_SEPARATOR);

    let usable_cols = (cols as usize).saturating_sub(1);
    let prefix_visible = 1 + agent.len() + 1 + SESSION_SEPARATOR.len();
    let title_budget = usable_cols.saturating_sub(prefix_visible);
    let title_visible = char_count(session);
    if title_visible <= title_budget {
        append(output, &mut position, session);
    } else if title_budget > 1 {
        let prefix = char_prefix(session, title_budget - 1);
        append(output, &mut position, prefix);
        append(output, &mut position, &ELLIPSIS);
    }
    append(output, &mut position, b"\x1b[0m");
    position
}

fn detect_hostname() -> String {
    for variable in ["AI_JAIL_HOSTNAME", "AI_JAIL_HOST"] {
        if let Ok(host) = std::env::var(variable) {
            let trimmed = host.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    let mut buf = [0u8; 256];
    let ret = unsafe {
        nix::libc::gethostname(
            buf.as_mut_ptr() as *mut nix::libc::c_char,
            buf.len(),
        )
    };
    if ret == 0
        && let Some(pos) = buf.iter().position(|&byte| byte == 0)
        && let Ok(host) = std::str::from_utf8(&buf[..pos])
    {
        let trimmed = host.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("HOST"))
        .unwrap_or_else(|_| "host".to_string())
}

fn store_host(host: &str) {
    let bytes = host.as_bytes();
    let len = super::utf8_prefix_len(bytes, MAX_HOST);
    unsafe {
        HOST_BUF[..len].copy_from_slice(&bytes[..len]);
    }
    HOST_LEN.store(len, Ordering::SeqCst);
}

fn write_u16(value: u16, output: &mut [u8]) -> usize {
    if value == 0 {
        output[0] = b'0';
        return 1;
    }
    let mut digits = [0u8; 5];
    let mut len = 0;
    let mut value = value;
    while value > 0 {
        digits[len] = b'0' + (value % 10) as u8;
        len += 1;
        value /= 10;
    }
    for index in 0..len {
        output[index] = digits[len - index - 1];
    }
    len
}

fn append(output: &mut [u8], position: &mut usize, bytes: &[u8]) {
    let available = output.len().saturating_sub(*position);
    let len = bytes.len().min(available);
    output[*position..*position + len].copy_from_slice(&bytes[..len]);
    *position += len;
}

fn char_count(bytes: &[u8]) -> usize {
    std::str::from_utf8(bytes)
        .map(|value| value.chars().count())
        .unwrap_or(bytes.len())
}

fn char_prefix(bytes: &[u8], columns: usize) -> &[u8] {
    let Ok(value) = std::str::from_utf8(bytes) else {
        return &bytes[..bytes.len().min(columns)];
    };
    let mut end = 0;
    for (index, ch) in value.char_indices().take(columns) {
        end = index + ch.len_utf8();
    }
    &bytes[..end]
}

#[cfg(test)]
pub(super) fn set_host(host: &str) {
    store_host(&crate::output::escape_control_bytes(host));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostname_is_non_empty() {
        assert!(!detect_hostname().is_empty());
    }

    #[test]
    fn host_badge_is_rendered() {
        set_host("rock");
        let mut output = [0u8; 128];
        let (len, visible) = format_host_badge(80, b"\x1b[37;40m", &mut output);
        assert_eq!(visible, 7);
        assert!(output[..len].windows(4).any(|window| window == b"rock"));
    }
}
