//! Is a turn's last message a plan that waits for a go-ahead? Muse has no plan mode and no event for one: its
//! built-in `plan` skill writes the plan as an ordinary answer and stops.
//!
//! THE SIGN is the frame that skill puts around a plan (Muse 1.5.5). Its reply starts with
//!
//! ```text
//!   Here's the plan. I haven't made any changes yet. Reply `go` to start, or tell me what to adjust.
//! ```
//!
//! and ends with that line's second half again: "Reply `go` to start, or tell me what to adjust." So the closing
//! line names `go` in backticks (the word to answer with, the same in every language) and is a repeat of how
//! the message began. The words themselves are never compared, so a handoff in another language counts too, as
//! long as Muse repeats it. A plan saved to a file, one that is carried out at once and one written without the
//! skill have no such frame: they are missed, and the turn is simply done. That is the side to err on.

/// How many lines at the top may hold the opening line (Muse puts it first, perhaps in two).
const OPENING_LINES: usize = 3;
/// The word that starts the work, as the skill writes it.
const GO: &str = "`go`";

/// `message`, trimmed, when it is a plan that waits for an answer.
pub fn waiting_plan(message: &str) -> Option<&str> {
    let message = message.trim();
    let mut lines = message.lines().map(bare).filter(|l| !l.is_empty());
    let closing = lines.next_back()?;
    // The word alone is no sentence to answer.
    if !closing.contains(GO) || closing == GO {
        return None;
    }
    let opened = lines
        .by_ref()
        .take(OPENING_LINES)
        .any(|line| line.ends_with(closing));
    // Something has to stand between the two: the plan.
    (opened && lines.next().is_some()).then_some(message)
}

/// A line without the emphasis, the quote mark and the full stop it may be wrapped in.
fn bare(line: &str) -> &str {
    line.trim_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '_' | '>' | '.' | '。'))
}

#[cfg(test)]
mod tests {
    use super::waiting_plan;

    const OPENING: &str = "Here's the plan. I haven't made any changes yet. Reply `go` to start, or tell me what to adjust.";
    const CLOSING: &str = "Reply `go` to start, or tell me what to adjust.";
    const BODY: &str = "## Goal\n\nOne empty file.\n\n## Steps\n\n1. Create it.\n2. Check it.";

    #[test]
    fn the_plan_skills_frame_is_a_waiting_plan() {
        let plan = format!("{OPENING}\n\n{BODY}\n\n{CLOSING}");
        assert_eq!(waiting_plan(&format!("\n{plan}\n ")), Some(plan.as_str()));
        for framed in [
            // One line of plan, a saved plan's path, Windows line ends, emphasis.
            format!("{OPENING}\n\n1. Create it.\n2. Check it.\n\n{CLOSING}"),
            format!("{OPENING}\n\n{BODY}\n\nSaved in `PLAN.md`.\n\n{CLOSING}"),
            plan.replace('\n', "\r\n"),
            format!("{OPENING}\n\n{BODY}\n\n**{CLOSING}**"),
            // The opening on two lines.
            format!(
                "Here's the plan. I haven't made any changes yet.\n{CLOSING}\n\n{BODY}\n\n{CLOSING}"
            ),
            // Other languages.
            format!(
                "これが計画です。まだ何も変更していません。`go` と返信すると始めます。\n\n{BODY}\n\n`go` と返信すると始めます。"
            ),
            format!(
                "Este es el plan. Aún no he cambiado nada. Responde `go` para empezar.\n\n{BODY}\n\nResponde `go` para empezar."
            ),
        ] {
            assert!(waiting_plan(&framed).is_some(), "{framed}");
        }
    }

    /// Ordinary answers, about the Go tool above all: none of them waits for a go-ahead.
    #[test]
    fn an_ordinary_answer_is_not_a_plan() {
        for answer in [
            String::new(),
            "done".to_owned(),
            "`go`\n\nbuild\n\n`go`".to_owned(),
            CLOSING.to_owned(),
            OPENING.to_owned(),
            format!("{OPENING}\n{CLOSING}"),
            format!("{OPENING}\n\n{BODY}"),
            format!("{BODY}\n\n{CLOSING}"),
            // Quoted further down, not how the message begins.
            format!("The skill works like this.\n\n{BODY}\n\n{OPENING}\n\n{BODY}\n\n{CLOSING}"),
            format!(
                "I used `go` to build it.\n\n{BODY}\n\nRun it again with `go` when you change it."
            ),
            format!("Here's the plan.\n\n{BODY}\n\nShall I go ahead?"),
            format!("Say when.\n\n{BODY}\n\nSay when."),
        ] {
            assert_eq!(waiting_plan(&answer), None, "{answer}");
        }
    }
}
