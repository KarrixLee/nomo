//! Muse Code's questions: the card the app's picker answers, and the phone's answer in Muse's terms.

use std::collections::{BTreeSet, HashSet};

use serde_json::{Value, json};

use super::card::Card;
use super::hook;
use super::msp::{Question, QuestionAnswer, UserInput};
use super::shown::shown;
use crate::base::json::JsonObject;
use crate::base::jsstr::utf16_len;

/// Muse's own limit for a typed answer and a note, in characters.
const ANSWER_TEXT_MAX: usize = 500;
/// Muse offers two or three options; a question with more than this is the terminal's.
const OPTIONS_MAX: usize = 16;
/// Steps spent on reading one answer before it counts as unclear.
const STEPS_MAX: usize = 2000;

/// How many picks a question takes, when Muse limits them: `(least, most)`.
fn limits(q: &Question) -> (usize, usize) {
    let of = |v: &Option<Value>, or: usize| {
        v.as_ref()
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(or)
    };
    (of(&q.selection.min, 0), of(&q.selection.max, usize::MAX))
}

/// The question as the card words it. The phone sends its answer back under these very words.
fn words(q: &Question) -> String {
    let text = shown(&q.question);
    if !q.multiple() {
        return text.into_owned();
    }
    let most = q.options.len();
    match limits(q) {
        (least, max) if least <= 1 && max >= most => text.into_owned(),
        (least, max) if max >= most => format!("{text} (pick at least {least})"),
        (least, max) if least <= 1 => format!("{text} (pick at most {max})"),
        (least, max) if least == max => format!("{text} (pick {max})"),
        (least, max) => format!("{text} (pick {least} to {max})"),
    }
}

/// The card for a question: Claude Code's `AskUserQuestion`. `None` when a phone answer could not be told apart
/// (no question, two with the same text, two options that read the same).
pub fn question_card(asked: &UserInput) -> Option<Card> {
    let mut texts = HashSet::new();
    let clear = |q: &Question| {
        let mut labels = HashSet::new();
        q.options.len() <= OPTIONS_MAX && q.options.iter().all(|o| labels.insert(shown(&o.label)))
    };
    if asked.questions.is_empty()
        || !asked
            .questions
            .iter()
            .all(|q| texts.insert(words(q)) && clear(q))
    {
        return None;
    }
    let questions: Vec<Value> = asked
        .questions
        .iter()
        .map(|q| {
            let options: Vec<Value> = q
                .options
                .iter()
                .map(|o| {
                    let description = o.description.as_deref().unwrap_or("");
                    json!({ "label": shown(&o.label), "description": shown(description) })
                })
                .collect();
            json!({
                "question": words(q),
                "header": shown(&q.header),
                "options": options,
                "multiSelect": q.multiple(),
            })
        })
        .collect();
    let mut input = JsonObject::new();
    input.insert("questions".to_owned(), questions.into());
    Some(Card {
        tool_name: "AskUserQuestion".to_owned(),
        tool_input: input,
        summary: None,
        detail: None,
        facts: Vec::new(),
        facts_omitted: 0,
        args: Vec::new(),
        args_omitted: 0,
        project: None,
        controls: hook::controls(true),
    })
}

/// The phone's answers as Muse takes them, or `None` when one of them cannot be said in Muse's terms: a partial
/// or a guessed answer is never sent.
pub fn answers(asked: &UserInput, input: &JsonObject) -> Option<Vec<QuestionAnswer>> {
    let given = input.get("answers")?.as_object()?;
    let notes = input.get("annotations").and_then(Value::as_object);
    asked
        .questions
        .iter()
        .map(|q| {
            let words = words(q);
            let text = given.get(&words)?.as_str()?;
            let note = notes
                .and_then(|n| n.get(&words)?.get("notes")?.as_str())
                .filter(|n| !n.is_empty());
            one_answer(q, text, note)
        })
        .collect()
}

fn fits(text: &str) -> bool {
    utf16_len(text) <= ANSWER_TEXT_MAX
}

fn one_answer(q: &Question, text: &str, note: Option<&str>) -> Option<QuestionAnswer> {
    if text.is_empty() || note.is_some_and(|n| !fits(n)) {
        return None;
    }
    let mut answer = QuestionAnswer {
        question_id: q.id.clone(),
        note: note.map(str::to_owned),
        ..QuestionAnswer::default()
    };
    if !q.multiple() {
        match q.options.iter().find(|o| shown(&o.label) == text) {
            Some(o) => answer.selected_label = Some(o.label.clone()),
            None if fits(text) => answer.free_text = Some(text.to_owned()),
            None => return None,
        }
        return Some(answer);
    }
    let (picks, own) = read_picks(q, text)?;
    let (least, most) = limits(q);
    let count = picks.len() + usize::from(own.is_some());
    if count < least || count > most || own.as_deref().is_some_and(|t| !fits(t)) {
        return None;
    }
    answer.selected_labels = picks
        .iter()
        .filter_map(|at| q.options.get(*at).map(|o| o.label.clone()))
        .collect();
    answer.free_text = own;
    Some(answer)
}

/// Every way to read one answer: the options picked (by place) and the user's own words after them.
type Readings = BTreeSet<(Vec<usize>, Option<String>)>;

/// The hold joins several picks with ", " and puts the user's own words last. A label may hold a comma itself, so
/// one text can be read in several ways: the one way in which labels are all of it is taken, else the one way
/// with own words at the end. Two of either: nobody knows which was tapped, so it is no answer.
fn read_picks(q: &Question, text: &str) -> Option<(Vec<usize>, Option<String>)> {
    let labels: Vec<String> = q
        .options
        .iter()
        .map(|o| shown(&o.label).into_owned())
        .collect();
    let mut readings = Readings::new();
    let mut steps = 0;
    read(&labels, text, &mut Vec::new(), &mut readings, &mut steps);
    if steps >= STEPS_MAX {
        return None;
    }
    let (whole, with_words): (Vec<_>, Vec<_>) =
        readings.into_iter().partition(|(_, own)| own.is_none());
    let mut ways = if whole.is_empty() { with_words } else { whole };
    if ways.len() == 1 { ways.pop() } else { None }
}

fn read(
    labels: &[String],
    rest: &str,
    picked: &mut Vec<usize>,
    out: &mut Readings,
    steps: &mut usize,
) {
    *steps += 1;
    if *steps >= STEPS_MAX {
        return;
    }
    let mut any = false;
    for (at, label) in labels.iter().enumerate() {
        if label.is_empty() || picked.contains(&at) {
            continue;
        }
        let Some(after) = rest.strip_prefix(label.as_str()) else {
            continue;
        };
        if after.is_empty() {
            any = true;
            let mut all = picked.clone();
            all.push(at);
            out.insert((all, None));
        } else if let Some(after) = after.strip_prefix(", ") {
            any = true;
            picked.push(at);
            read(labels, after, picked, out, steps);
            picked.pop();
        }
    }
    if !any && !rest.is_empty() {
        out.insert((picked.clone(), Some(rest.to_owned())));
    }
}
