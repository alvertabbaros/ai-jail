//! Claude session title adapter.
//!
//! Claude owns the terminal title and updates it on rename and resume. Keeping
//! OSC as the live source avoids races with `.claude.json`, which may lag
//! behind rapid in-process session switches.

use super::{clear_session, sanitize_title, store_session};

pub(super) fn observe_title(raw_title: &[u8]) -> bool {
    let safe_title = sanitize_title(raw_title);
    let title = normalized_title(&safe_title);
    if title == "Claude Code" {
        clear_session()
    } else {
        store_session(title)
    }
}

fn normalized_title(title: &str) -> &str {
    title
        .trim()
        .strip_prefix('✳')
        .map(str::trim)
        .unwrap_or_else(|| title.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_claude_decoration() {
        assert_eq!(normalized_title("✳ OAuth fix"), "OAuth fix");
        assert_eq!(normalized_title(" OAuth fix "), "OAuth fix");
    }

    #[test]
    fn generic_title_clears_previous_session() {
        store_session("previous");
        assert!(observe_title("✳ Claude Code".as_bytes()));
        assert!(super::super::active_title_for_test().is_none());
    }
}
