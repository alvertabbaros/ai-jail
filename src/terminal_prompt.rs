//! Host prompt answered in ai-jail's own terminal, drawn over the status
//! bar. In an SSH session a desktop notification opens on a screen nobody
//! is watching, and the host is refused without the user knowing why.
//!
//! The connection's thread waits in [`HostPrompt::ask`]; the PTY IO loop
//! draws the question and answers it from the real keyboard.

// Only Linux asks before refusing a host; the IO loop is shared.
#![cfg_attr(target_os = "macos", allow(dead_code))]

use std::{
    borrow::Cow,
    net::IpAddr,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use crate::proxy::{HostPrompt, PromptAnswer, prompt_label};

const KEYS: &str = " · Ctrl-] a allow · Ctrl-] d deny ";

// Agents may switch the real terminal to the kitty or modifyOtherKeys
// encodings, where these keys are no longer single bytes. Kitty also adds
// 128 to the modifier while NumLock is on.
const PREFIX: &[&[u8]] =
    &[b"\x1d", b"\x1b[93;5u", b"\x1b[93;133u", b"\x1b[27;5;93~"];
const ALLOW: &[&[u8]] = &[b"a", b"\x1b[97u", b"\x1b[97;1u", b"\x1b[97;129u"];
const DENY: &[&[u8]] = &[b"d", b"\x1b[100u", b"\x1b[100;1u", b"\x1b[100;129u"];

struct Pending {
    question: String,
    /// Set once drawn. Until then the chord is not taken, so a chord meant
    /// for the previous question cannot approve one nobody has read.
    shown: bool,
    armed: bool,
    answer: Option<PromptAnswer>,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static ANSWERED: Condvar = Condvar::new();
/// One question at a time; the others wait their turn here.
pub(crate) static TURN: Mutex<()> = Mutex::new(());

fn pending() -> MutexGuard<'static, Option<Pending>> {
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct TerminalPrompt {
    /// Command name shown in the question.
    pub label: String,
    pub timeout: Duration,
}

impl HostPrompt for TerminalPrompt {
    fn ask(&self, host: &str, port: u16, internal: &[IpAddr]) -> PromptAnswer {
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let mut slot = pending();
        *slot = Some(Pending::new(question(&self.label, host, port, internal)));
        crate::statusbar::request_redraw();
        let (mut slot, _) = ANSWERED
            .wait_timeout_while(slot, self.timeout, |slot| {
                slot.as_ref().is_some_and(|p| p.answer.is_none())
            })
            .unwrap_or_else(PoisonError::into_inner);
        let answer = slot.take().and_then(|p| p.answer);
        crate::statusbar::request_redraw();
        answer.unwrap_or(PromptAnswer::NoAnswer)
    }
}

/// The host comes last: [`Pending::line`] cuts from the front, and the end
/// of a name is what tells whose it is.
fn question(label: &str, host: &str, port: u16, internal: &[IpAddr]) -> String {
    let label = prompt_label(label);
    let host = crate::output::escape_control_bytes(host);
    if internal.is_empty() {
        return format!(" ai-jail: {label} → {host}:{port}");
    }
    let addresses: Vec<String> =
        internal.iter().map(ToString::to_string).collect();
    format!(
        " ai-jail: {label} → [{}] {host}:{port} INTERNAL",
        addresses.join(", ")
    )
}

impl Pending {
    fn new(question: String) -> Self {
        Pending {
            question,
            shown: false,
            armed: false,
            answer: None,
        }
    }

    /// The question and its keys in at most `cols` columns.
    fn line(&self, cols: usize) -> String {
        let budget = cols.saturating_sub(KEYS.chars().count());
        let len = self.question.chars().count();
        let question = if len <= budget {
            self.question.clone()
        } else {
            let skip = len + 1 - budget.max(1);
            format!("…{}", self.question.chars().skip(skip).collect::<String>())
        };
        // Wrapping on the last row would scroll the agent's screen.
        format!("{question}{KEYS}").chars().take(cols).collect()
    }

    /// Take the answer chord out of `input` and return what is left for
    /// the agent. A sequence split across reads is not recognized: it
    /// reaches the agent whole and the question stays open.
    fn filter(&mut self, mut input: &[u8]) -> Vec<u8> {
        let strip = |input: &'_ [u8], keys: &[&[u8]]| {
            keys.iter()
                .find(|key| input.starts_with(key))
                .map(|key| key.len())
        };
        let mut left = Vec::with_capacity(input.len());
        while self.answer.is_none() && !input.is_empty() {
            if let Some(len) = strip(input, PREFIX) {
                self.armed = true;
                input = &input[len..];
                continue;
            }
            if std::mem::take(&mut self.armed) {
                let allow = strip(input, ALLOW);
                if let Some(len) = allow.or_else(|| strip(input, DENY)) {
                    self.answer = Some(if allow.is_some() {
                        PromptAnswer::Allow
                    } else {
                        PromptAnswer::Deny
                    });
                    input = &input[len..];
                    continue;
                }
            }
            left.push(input[0]);
            input = &input[1..];
        }
        left.extend_from_slice(input);
        left
    }
}

/// Whether a question is waiting for its answer.
pub(crate) fn is_pending() -> bool {
    pending().as_ref().is_some_and(|p| p.answer.is_none())
}

/// What the status bar shows instead of its own row while a question
/// waits. The first call rings the bell.
pub(crate) fn bar_line(cols: usize) -> Option<String> {
    let mut slot = pending();
    let prompt = slot.as_mut().filter(|p| p.answer.is_none())?;
    let bell = if std::mem::replace(&mut prompt.shown, true) {
        ""
    } else {
        "\x07"
    };
    Some(format!("{bell}{}", prompt.line(cols)))
}

/// Keyboard input on its way to the agent, minus an answer chord. With no
/// question on screen the bytes come back untouched.
pub(crate) fn intercept(input: &[u8]) -> Cow<'_, [u8]> {
    let mut slot = pending();
    let Some(prompt) = slot.as_mut().filter(|p| p.shown && p.answer.is_none())
    else {
        return Cow::Borrowed(input);
    };
    let left = prompt.filter(input);
    if prompt.answer.is_some() {
        ANSWERED.notify_all();
    }
    Cow::Owned(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown() -> Pending {
        Pending {
            shown: true,
            ..Pending::new("q".into())
        }
    }

    #[test]
    fn chord_answers_in_every_encoding_and_never_reaches_the_agent() {
        for prefix in PREFIX {
            for (keys, answer) in
                [(ALLOW, PromptAnswer::Allow), (DENY, PromptAnswer::Deny)]
            {
                for key in keys {
                    // Two reads, as typed.
                    let mut prompt = shown();
                    assert!(prompt.filter(prefix).is_empty());
                    assert_eq!(prompt.answer, None);
                    assert!(prompt.filter(key).is_empty());
                    assert_eq!(prompt.answer, Some(answer));

                    // One read, with typing around it.
                    let mut prompt = shown();
                    let input = [b"x", *prefix, *key, b"\x1day"].concat();
                    assert_eq!(prompt.filter(&input), b"x\x1day");
                    assert_eq!(prompt.answer, Some(answer));
                }
            }
        }
    }

    #[test]
    fn any_other_key_disarms_the_chord_and_reaches_the_agent() {
        // Arrow, Ctrl-a in kitty, Alt-a, and upper case are not answers.
        for key in [&b"x"[..], b"\x1b[A", b"\x1b[97;5u", b"\x1ba", b"A"] {
            let mut prompt = shown();
            assert!(prompt.filter(b"\x1d").is_empty());
            assert_eq!(prompt.filter(key), key);
            assert_eq!(prompt.filter(b"ad"), b"ad");
            assert_eq!(prompt.answer, None);
        }
    }

    #[test]
    fn plain_typing_does_not_answer() {
        let mut prompt = shown();
        let input = "a d é\r\x1b[200~paste\x1b[201~".as_bytes();
        assert_eq!(prompt.filter(input), input);
        assert_eq!(prompt.answer, None);
    }

    #[test]
    fn question_names_the_agent_host_and_internal_addresses() {
        assert_eq!(
            question("claude", "example.com", 443, &[]),
            " ai-jail: claude → example.com:443"
        );
        assert_eq!(
            question("evil\nname", "a\x1b]0;b\x07", 1, &[]),
            " ai-jail: the sandboxed command → a?]0;b?:1"
        );
        let internal: Vec<IpAddr> =
            vec!["10.0.0.5".parse().unwrap(), "fd00::5".parse().unwrap()];
        assert_eq!(
            question("claude", "gitlab.lan", 443, &internal),
            " ai-jail: claude → [10.0.0.5, fd00::5] gitlab.lan:443 INTERNAL"
        );
    }

    #[test]
    fn narrow_line_keeps_the_end_of_the_host_and_the_keys() {
        let prompt = Pending::new(question(
            "claude",
            "github.com.login.evil.example",
            443,
            &[],
        ));
        let full = prompt.line(120);
        assert!(full.starts_with(" ai-jail: claude → github.com."));
        assert!(full.ends_with(KEYS));

        let narrow = prompt.line(55);
        assert_eq!(narrow.chars().count(), 55);
        assert!(narrow.starts_with('…'), "{narrow}");
        assert!(narrow.contains("evil.example:443 · Ctrl-]"), "{narrow}");
        for cols in 0..40 {
            assert!(prompt.line(cols).chars().count() <= cols);
        }
    }

    #[test]
    fn unanswered_question_times_out_as_no_answer() {
        let prompt = TerminalPrompt {
            label: "claude".into(),
            timeout: Duration::from_millis(50),
        };
        assert_eq!(
            prompt.ask("timeout.test", 443, &[]),
            PromptAnswer::NoAnswer
        );
    }

    #[test]
    fn ask_returns_the_chord_typed_after_the_question_is_shown() {
        let asking = std::thread::spawn(|| {
            TerminalPrompt {
                label: "claude".into(),
                timeout: Duration::from_secs(20),
            }
            .ask("chord.test", 443, &[])
        });
        let is_ours = || {
            pending()
                .as_ref()
                .is_some_and(|p| p.question.contains("chord.test"))
        };
        while !is_ours() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Not drawn yet: the chord belongs to the agent.
        assert_eq!(&*intercept(b"\x1da"), b"\x1da");
        assert!(bar_line(80).unwrap().starts_with("\x07 ai-jail"));
        assert!(bar_line(80).unwrap().starts_with(" ai-jail"));
        assert!(intercept(b"\x1da").is_empty());
        assert_eq!(asking.join().unwrap(), PromptAnswer::Allow);
    }

    #[test]
    fn input_is_untouched_with_no_question() {
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let input = b"\x1da\x1b[93;5u\x1b[97u\x1d";
        assert!(matches!(intercept(input), Cow::Borrowed(b) if b == input));
        assert_eq!(bar_line(80), None);
        assert!(!is_pending());
    }
}
