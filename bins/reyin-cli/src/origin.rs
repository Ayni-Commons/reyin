//! Who started a batch: the local-origin proof of the command line.
//!
//! A batch may print through a driver that has not passed the hostile-value test set only
//! when a person started it from a local file, by hand. For the command line that means
//! exactly one thing: `reyin batch run` was run with standard input and standard output on a
//! terminal, no `--yes`, and the person typed the confirmation. Anything else (a pipe, a
//! script, `--yes`, a flow, a webhook or the control API) is unattended and never gets a
//! [`LocalUserStart`].
//!
//! The rules are kept in one place:
//!
//! * [`TypedConfirmation`] has a private constructor, reachable only from [`confirm`] after a
//!   terminal answered with the expected text.
//! * [`TypedConfirmation::into_start`] is the only call of `LocalUserProof::cli_start` in the
//!   crate (a source-scan test checks it).
//! * The terminal check is the [`Terminal`] trait. Production binds [`RealTerminal`], which
//!   asks the operating system whether the two descriptors are terminals and reads no
//!   environment variable and no flag. Tests of the decision logic use a fake; the
//!   black-box tests drive the real binary through a pseudo-terminal or pipes.

use std::io::{BufRead, IsTerminal, Write};

use reyin_core::LocalUserStart;
use reyin_local_origin::LocalUserProof;

/// What the confirmation needs from the outside world.
pub(crate) trait Terminal {
    /// Whether standard input and standard output are both terminals.
    fn is_interactive(&self) -> bool;
    /// Whether standard error is a terminal too. The commands that ask a person to decide
    /// print what they decide on, and the prompt, on standard error: with it hidden a typed
    /// answer would approve what nobody saw. The default says yes (the fakes of the decision
    /// logic have one terminal).
    #[cfg_attr(not(unix), allow(dead_code))]
    fn review_visible(&self) -> bool {
        true
    }
    /// Show `prompt` and read one line the person typed. `None` when nothing was read.
    fn ask(&mut self, prompt: &str) -> Option<String>;
    /// Throw away input that was typed or pasted before the prompt was shown, so an answer
    /// that was already waiting is never taken as the person's reply. The default keeps
    /// nothing to discard.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn discard_pending_input(&mut self) {}
}

/// The real terminal: the operating system's answer, nothing else.
pub(crate) struct RealTerminal;

impl Terminal for RealTerminal {
    fn is_interactive(&self) -> bool {
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
    }

    fn review_visible(&self) -> bool {
        std::io::stderr().is_terminal()
    }

    fn discard_pending_input(&mut self) {
        #[cfg(unix)]
        {
            // Unread terminal input (text pasted after the command line, for instance) is
            // dropped: the confirmation must be typed after the prompt is on the screen.
            let _ =
                rustix::termios::tcflush(std::io::stdin(), rustix::termios::QueueSelector::IFlush);
        }
    }

    fn ask(&mut self, prompt: &str) -> Option<String> {
        // The prompt goes to standard error so `--json` keeps standard output clean; the
        // answer is read from standard input, which `is_interactive` proved is a terminal.
        let mut err = std::io::stderr();
        write!(err, "{prompt}").ok()?;
        err.flush().ok()?;
        let mut line = String::new();
        let read = std::io::stdin().lock().read_line(&mut line).ok()?;
        (read > 0).then_some(line)
    }
}

/// Proof that a person on a terminal typed the confirmation. Cannot be built elsewhere.
#[derive(Debug)]
#[must_use]
pub(crate) struct TypedConfirmation(());

impl TypedConfirmation {
    /// The token core needs for a user-started batch. The one place the proof is minted.
    pub(crate) fn into_start(self) -> LocalUserStart {
        let Self(()) = self;
        LocalUserStart::new(LocalUserProof::cli_start())
    }

    /// The value of the control API's `confirm` member: `true`, and only for a person who
    /// typed the confirmation. The caller is `commands::control::confirmed`, the one function
    /// that writes the member (a source-scan test checks it). The proof is spent here, so a
    /// confirmation answers one call.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn into_confirm_member(self) -> bool {
        let Self(()) = self;
        true
    }
}

/// How a start was decided.
#[derive(Debug)]
pub(crate) enum Decision {
    /// `--yes` was given: unattended, no prompt, no token.
    UnattendedYes,
    /// No terminal: unattended, no token. The caller needs `--yes`.
    UnattendedNoTerminal,
    /// A terminal, but the typed text was wrong or empty. Nothing starts.
    Declined,
    /// A person confirmed on a terminal.
    LocalUser(TypedConfirmation),
}

/// Decide the origin of a start. `expected` is the text the person must type.
pub(crate) fn confirm(
    terminal: &mut dyn Terminal,
    yes_flag: bool,
    prompt: &str,
    expected: &str,
) -> Decision {
    if yes_flag {
        return Decision::UnattendedYes;
    }
    if !terminal.is_interactive() {
        return Decision::UnattendedNoTerminal;
    }
    match terminal.ask(prompt) {
        Some(answer) if answer.trim() == expected => Decision::LocalUser(TypedConfirmation(())),
        _ => Decision::Declined,
    }
}

/// [`confirm`] for the control commands: input already waiting on the terminal is discarded
/// before the prompt is shown, so only an answer typed after the prompt counts.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn confirm_fresh(
    terminal: &mut dyn Terminal,
    yes_flag: bool,
    prompt: &str,
    expected: &str,
) -> Decision {
    if !yes_flag && terminal.is_interactive() {
        terminal.discard_pending_input();
    }
    confirm(terminal, yes_flag, prompt, expected)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    struct Fake {
        interactive: bool,
        answer: Option<&'static str>,
        asked: bool,
    }

    impl Terminal for Fake {
        fn is_interactive(&self) -> bool {
            self.interactive
        }
        fn ask(&mut self, _prompt: &str) -> Option<String> {
            self.asked = true;
            self.answer.map(str::to_owned)
        }
    }

    fn fake(interactive: bool, answer: Option<&'static str>) -> Fake {
        Fake {
            interactive,
            answer,
            asked: false,
        }
    }

    #[test]
    fn typed_confirmation_on_a_terminal_is_a_local_user() {
        let mut t = fake(true, Some("PRINT 3\n"));
        let d = confirm(&mut t, false, "?", "PRINT 3");
        let Decision::LocalUser(c) = d else {
            panic!("{d:?}")
        };
        assert_eq!(
            c.into_start().entry_point(),
            reyin_core::EntryPoint::Cli,
            "the token names the command line"
        );
    }

    #[test]
    fn the_command_line_local_user_cannot_produce_the_typed_origin() {
        // A typed origin is for records typed in the editor; the command line has no form, so a
        // `LocalUser` built from its token carries none.
        let mut t = fake(true, Some("PRINT 3\n"));
        let Decision::LocalUser(c) = confirm(&mut t, false, "?", "PRINT 3") else {
            panic!("not a local user")
        };
        let user = reyin_batch::LocalUser::from_start(c.into_start());
        assert!(user.typed_plan_origin().is_none());
        // Its local-file origin is still there for the batch start.
        assert!(user.plan_origin().is_local_file());
    }

    #[test]
    fn no_terminal_is_unattended_and_never_asks() {
        let mut t = fake(false, Some("PRINT 3"));
        assert!(matches!(
            confirm(&mut t, false, "?", "PRINT 3"),
            Decision::UnattendedNoTerminal
        ));
        assert!(!t.asked);
    }

    #[test]
    fn yes_flag_is_unattended_even_on_a_terminal_and_never_asks() {
        let mut t = fake(true, Some("PRINT 3"));
        assert!(matches!(
            confirm(&mut t, true, "?", "PRINT 3"),
            Decision::UnattendedYes
        ));
        assert!(!t.asked);
    }

    #[test]
    fn a_wrong_or_missing_answer_declines() {
        for answer in [Some("print 3"), Some("PRINT 4"), Some(""), None] {
            let mut t = fake(true, answer);
            assert!(matches!(
                confirm(&mut t, false, "?", "PRINT 3"),
                Decision::Declined
            ));
        }
    }

    /// The proof constructors are named only in this file: any mention of the identifiers
    /// (a call, a function pointer, a `use ... as` alias, a call split over lines) outside
    /// comments is a failure, and so is any other path to the proof type's constructors.
    #[test]
    fn cli_start_is_minted_only_in_origin_rs() {
        fn strip_comments(text: &str) -> String {
            let mut out = String::new();
            let mut depth = 0usize;
            let mut chars = text.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '/' && chars.peek() == Some(&'*') {
                    chars.next();
                    depth += 1;
                } else if depth > 0 && c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    depth -= 1;
                } else if depth == 0 {
                    out.push(c);
                }
            }
            out.lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n")
        }
        fn walk(dir: &std::path::Path, hits: &mut Vec<String>) {
            // Built from parts so this file does not name them in one piece.
            let names = [
                ["cli", "_start"].concat(),
                ["editor", "_start"].concat(),
                ["Local", "UserProof"].concat(),
                ["reyin_local", "_origin"].concat(),
            ];
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, hits);
                } else if p.extension().is_some_and(|x| x == "rs") && !p.ends_with("origin.rs") {
                    let code = strip_comments(&std::fs::read_to_string(&p).unwrap());
                    if names.iter().any(|n| code.contains(n.as_str())) {
                        hits.push(p.display().to_string());
                    }
                }
            }
        }
        let mut hits = Vec::new();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        walk(&root.join("src"), &mut hits);
        walk(&root.join("tests"), &mut hits);
        assert!(hits.is_empty(), "proof named outside origin.rs: {hits:?}");
    }

    /// The production terminal reads no environment variable and no flag.
    #[test]
    fn real_terminal_asks_only_the_operating_system() {
        let text = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/origin.rs"),
        )
        .unwrap();
        let start = text.find("impl Terminal for RealTerminal").unwrap();
        let end = text[start..].find("/// Proof that a person").unwrap();
        let body = &text[start..start + end];
        let env_call = ["std::", "env"].concat();
        assert!(!body.contains(&env_call) && !body.contains("var_os") && !body.contains("args"));
        assert!(body.contains("is_terminal"));
    }
}
