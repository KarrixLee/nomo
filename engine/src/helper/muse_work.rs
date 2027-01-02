//! Phone messages and Interrupts for Muse Code, off the helper's own thread and out of the drain's way
//! (`agents/muse/control.rs`): one of them may take 18 seconds when Muse does not answer, and the next phone
//! command must not wait for that. Messages for the same session keep their order. An Interrupt means "stop": the messages
//! sent before it that still wait are refused, and it goes ahead of the later ones.
//!
//! A job whose turn comes late is checked again: the phone may have asked more than two minutes ago, or this
//! computer may be paired with another phone by then.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::Value;
use tokio::sync::{Mutex, mpsc};

use super::commands::command_is_fresh;
use super::run::HelperEnv;
use crate::agents::Agent;
use crate::agents::muse::control::{self, Act, NotDone};
use crate::agents::muse::msp::Muse;
use crate::base::clock::UnixMillis;
use crate::base::config::{PairingId, load_config};
use crate::base::json::{JsonObject, set_key};
use crate::base::paths::{StatePaths, process_env};
use crate::base::program::find_muse;
use crate::session::marker::{MessageId, Receipt, write_receipt};
use crate::session::{ConversationId, SessionId};

/// Jobs started and not yet reported, at most. One past it is refused, honestly. Only an Interrupt always gets in:
/// one may wait per session besides.
const JOBS_MAX: usize = 16;

/// One thing to do in a live session.
#[derive(Debug)]
pub struct MuseJob {
    pub session: SessionId,
    /// The pairing whose phone asked.
    pub pairing: PairingId,
    /// When the phone asked (epoch ms, sealed by it).
    pub sent: f64,
    pub act: Act,
    /// The message whose receipt tells the phone what became of it.
    pub message: Option<(ConversationId, MessageId)>,
}

/// One session's jobs: `turn` lets one run at a time, and it takes the first of `waiting`. A job in here has no
/// receipt yet. BOUND: as [`MuseWork`].
#[derive(Debug, Default)]
struct Order {
    turn: Mutex<()>,
    waiting: RefCell<VecDeque<Waiting>>,
}

#[derive(Debug)]
struct Waiting {
    job: MuseJob,
    /// The command's trace line so far.
    line: JsonObject,
}

impl Order {
    /// Behind everything that waits. An Interrupt goes ahead of what was sent after it, and takes out everything
    /// sent before it, an older Interrupt too: that comes back, never to be done.
    fn push(&self, next: Waiting) -> Vec<Waiting> {
        let is_interrupt = |w: &Waiting| matches!(w.job.act, Act::Interrupt { .. });
        let mut waiting = self.waiting.borrow_mut();
        if !is_interrupt(&next) {
            waiting.push_back(next);
            return Vec::new();
        }
        let (stopped, mut stay): (VecDeque<Waiting>, VecDeque<Waiting>) =
            waiting.drain(..).partition(|w| w.job.sent <= next.job.sent);
        let at = stay.iter().position(|w| !is_interrupt(w));
        stay.insert(at.unwrap_or(stay.len()), next);
        *waiting = stay;
        stopped.into()
    }
}

/// BOUND: [`JOBS_MAX`] jobs and one Interrupt per session; `order` keeps an entry only while a job of that session runs.
#[derive(Debug)]
pub struct MuseWork {
    order: HashMap<SessionId, Rc<Order>>,
    open: usize,
    tell: mpsc::Sender<SessionId>,
    told: mpsc::Receiver<SessionId>,
    finished: Vec<SessionId>,
    /// Sessions of refused messages, whose receipts are still to be sent. BOUND: [`JOBS_MAX`] (one left out
    /// goes with the session's next frame).
    refused: Vec<SessionId>,
}

impl MuseWork {
    pub fn new() -> Self {
        let (tell, told) = mpsc::channel(JOBS_MAX);
        Self {
            order: HashMap::new(),
            open: 0,
            tell,
            told,
            finished: Vec::new(),
            refused: Vec::new(),
        }
    }

    /// Resolves when a job has ended. Its session then waits for [`MuseWork::take_finished`].
    pub async fn ended(&mut self) {
        // Never `None`: this holds a sender itself.
        if let Some(session) = self.told.recv().await {
            self.finished.push(session);
        }
    }

    /// The sessions whose jobs have ended since the last call.
    pub fn take_finished(&mut self) -> Vec<SessionId> {
        while let Ok(session) = self.told.try_recv() {
            self.finished.push(session);
        }
        self.open = self.open.saturating_sub(self.finished.len());
        self.order.retain(|_, order| Rc::strong_count(order) > 1);
        let mut all = std::mem::take(&mut self.finished);
        all.append(&mut self.refused);
        all
    }

    /// Does this very message wait for its turn? It has no receipt until then.
    pub fn is_queued(&self, session: &SessionId, mid: &MessageId) -> bool {
        self.order.get(session).is_some_and(|order| {
            order
                .waiting
                .borrow()
                .iter()
                .any(|w| w.job.message.as_ref().is_some_and(|(_, m)| m == mid))
        })
    }

    /// Do `job` in the background. `line` is the command's trace line so far: it is finished and written when
    /// the job is.
    pub fn start(&mut self, env: &HelperEnv, mut line: JsonObject, job: MuseJob) {
        // Cloned on purpose: the job outlives this drain on its own local task.
        let (paths, trace, clock) = (env.paths.clone(), env.trace.clone(), env.seams.clock);
        if self.open >= JOBS_MAX && !matches!(job.act, Act::Interrupt { .. }) {
            report(&mut line, &paths.sessions_dir(), &job, Err(NotDone::Busy));
            trace.write(clock.now(), &line);
            // Its receipt goes out with the jobs that are still open.
            if self.refused.len() < JOBS_MAX {
                self.refused.extend(job.message.map(|_| job.session));
            }
            return;
        }
        let order = Rc::clone(self.order.entry(job.session.clone()).or_default());
        let session = job.session.clone();
        // Their receipts go out with the session's next job that ends: the one they waited for, or their own task.
        let stopped = order.push(Waiting { job, line });
        let has_task = !stopped.is_empty();
        for Waiting { job, mut line } in stopped {
            let why = Err(NotDone::Interrupted);
            report(&mut line, &paths.sessions_dir(), &job, why);
            trace.write(clock.now(), &line);
        }
        // The task of one it took out does this one: an Interrupt asked for again and again adds nothing.
        if has_task {
            return;
        }
        self.open += 1;
        let tell = self.tell.clone();
        drop(tokio::task::spawn_local(async move {
            let _turn = order.turn.lock().await;
            // One task per job, so there is one, unless an Interrupt took it out. No pause from here to the receipt.
            let next = order.waiting.borrow_mut().pop_front();
            let Some(Waiting { job, mut line }) = next else {
                let _ = tell.send(session).await;
                return;
            };
            let now = clock.now();
            let sessions = paths.sessions_dir();
            let result = match still_wanted(&paths, &job, now).and_then(|()| claim(&sessions, &job))
            {
                Ok(()) => {
                    let folder = paths.root().to_path_buf();
                    perform(folder, job.session.clone(), job.act.clone(), now).await
                }
                Err(why) => Err(why),
            };
            report(&mut line, &sessions, &job, result);
            trace.write(clock.now(), &line);
            // Waits only while more Interrupts than usual end at once, until the helper has read the first.
            let _ = tell.send(session).await;
        }));
    }
}

/// Its turn has come: is it still what this phone wants, now?
fn still_wanted(paths: &StatePaths, job: &MuseJob, now: UnixMillis) -> Result<(), NotDone> {
    if !command_is_fresh(job.sent, now) {
        return Err(NotDone::TooOld);
    }
    if load_config(paths).is_none_or(|c| c.pairing_id != job.pairing) {
        return Err(NotDone::OtherPairing);
    }
    Ok(())
}

/// The message's `w` receipt, on disk before Muse is asked.
fn claim(sessions: &std::path::Path, job: &MuseJob) -> Result<(), NotDone> {
    match &job.message {
        Some((conv, mid)) => {
            write_receipt(sessions, conv, mid, Receipt::Waking).map_err(|_| NotDone::Unsaved)
        }
        None => Ok(()),
    }
}

impl Default for MuseWork {
    fn default() -> Self {
        Self::new()
    }
}

async fn perform(
    folder: PathBuf,
    session: SessionId,
    act: Act,
    now: UnixMillis,
) -> Result<(), NotDone> {
    tokio::task::spawn_blocking(move || {
        let program = find_muse(&process_env).map_err(|_| NotDone::NotAttachable)?;
        let muse = Muse {
            program: &program,
            folder: &folder,
        };
        control::perform(muse, &session, &act, now.0)
    })
    .await
    .unwrap_or(Err(NotDone::NotAttachable))
}

/// What became of it, for the phone (a message's receipt) and for the trace.
fn report(
    line: &mut JsonObject,
    sessions: &std::path::Path,
    job: &MuseJob,
    result: Result<(), NotDone>,
) {
    let message = job.message.is_some();
    let (outcome, receipt) = match (message, result) {
        (true, Ok(())) => ("reply-resumed", Some(Receipt::Delivered)),
        // Sent, and no word back: it may well be in the session. The receipt stays "w", never "refused".
        (true, Err(NotDone::Unknown(_))) => ("reply-unknown", None),
        (true, Err(_)) => ("reply-rejected", Some(Receipt::Refused)),
        (false, Ok(())) => ("interrupt-sent", None),
        (false, Err(NotDone::Unknown(_))) => ("interrupt-unknown", None),
        (false, Err(_)) => ("interrupt-failed", None),
    };
    if let (Some((conv, mid)), Some(receipt)) = (&job.message, receipt) {
        // Best effort: without it the phone keeps "waking", which is also true.
        drop(write_receipt(sessions, conv, mid, receipt));
    }
    set_key(line, "agent", Agent::Muse.as_str().into());
    set_key(line, "result", outcome.into());
    if let Err(why) = result {
        set_key(line, "why", why.as_str().into());
    }
    if let Some((_, mid)) = &job.message {
        set_key(line, "mid", Value::from(mid.as_str()));
    }
}

#[cfg(test)]
#[cfg(unix)] // the rig's
mod tests {
    use super::*;
    use crate::base::config::write_completed_config;
    use crate::helper::run::test_rig::Rig;
    use crate::session::marker::read_receipt;

    fn mid(n: usize) -> MessageId {
        MessageId::parse(&format!("message-{n:04}")).unwrap()
    }

    fn conv() -> ConversationId {
        ConversationId::parse("s1").unwrap()
    }

    /// A message (`Some`) or an Interrupt, asked `ago` ms before now.
    fn job(rig: &Rig, message: Option<usize>, ago: i64) -> MuseJob {
        #[expect(
            clippy::cast_precision_loss,
            reason = "epoch milliseconds are far below 2^53"
        )]
        let sent = (rig.env.now().0 - ago) as f64;
        MuseJob {
            session: SessionId::parse("s1").unwrap(),
            pairing: rig.config.pairing_id.clone(),
            sent,
            act: match message {
                Some(_) => Act::Say("hi".to_owned()),
                None => Act::Interrupt { turn: None },
            },
            message: message.map(|n| (conv(), mid(n))),
        }
    }

    fn line(id: &str) -> JsonObject {
        let mut line = JsonObject::new();
        line.insert("id".to_owned(), id.into());
        line
    }

    /// The trace's `(id, why)`.
    fn traced(rig: &Rig) -> Vec<(String, String)> {
        let text = std::fs::read_to_string(rig.env.paths.session_trace()).unwrap_or_default();
        text.lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .map(|l| {
                let text = |k: &str| l[k].as_str().unwrap_or("").to_owned();
                (text("id"), text("why"))
            })
            .collect()
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// No task runs before the first wait, so everything started here still waits: no message has a receipt, a
    /// repeat is known all the same, the 17th is refused, and a helper that starts anew knows none of them. (No
    /// job in this module reaches a `muse`: each one is too old by its turn, or never gets one.)
    #[test]
    fn what_waits_is_known_bounded_and_forgotten_by_a_restart() {
        let rig = Rig::new("muse-queue");
        let runtime = runtime();
        let local = tokio::task::LocalSet::new();
        let _runtime = runtime.enter();
        let _local = local.enter();
        let mut work = MuseWork::new();
        for n in 0..=JOBS_MAX {
            work.start(&rig.env, line("m"), job(&rig, Some(n), 0));
        }
        let session = SessionId::parse("s1").unwrap();
        for n in 0..JOBS_MAX {
            assert!(work.is_queued(&session, &mid(n)), "{n}");
            assert_eq!(read_receipt(&rig.sessions(), &conv(), &mid(n)), None);
        }
        assert!(!work.is_queued(&session, &mid(JOBS_MAX)));
        assert_eq!(
            read_receipt(&rig.sessions(), &conv(), &mid(JOBS_MAX)),
            Some(Receipt::Refused)
        );
        assert_eq!(traced(&rig), [("m".to_owned(), "busy".to_owned())]);
        assert!(!MuseWork::new().is_queued(&session, &mid(0)));
    }

    /// An Interrupt refuses the waiting messages sent before it, at once and with their receipt, and goes ahead of
    /// one sent after it. Every job is counted out again, and each is refused when its turn comes too late.
    #[test]
    fn an_interrupt_stops_what_was_sent_before_it_and_a_late_turn_is_refused() {
        let rig = Rig::new("muse-order");
        let receipt = |n: usize| read_receipt(&rig.sessions(), &conv(), &mid(n));
        tokio::task::LocalSet::new().block_on(&runtime(), async {
            let mut work = MuseWork::new();
            for (id, message, ago) in [
                ("m1", Some(1), 125_000),
                ("m2", Some(2), 124_000),
                ("m3", Some(3), 122_000),
                ("i1", None, 123_000),
                ("m4", Some(4), 121_000),
            ] {
                work.start(&rig.env, line(id), job(&rig, message, ago));
            }
            // Nothing has run yet.
            let refused = Some(Receipt::Refused);
            assert_eq!([1, 2, 3, 4].map(receipt), [refused, refused, None, None]);
            let session = SessionId::parse("s1").unwrap();
            assert!(!work.is_queued(&session, &mid(1)));
            assert!(work.is_queued(&session, &mid(3)));
            // The Interrupt took over the task of a message it stopped.
            for _ in 0..4 {
                work.ended().await;
            }
            assert_eq!((work.take_finished().len(), work.open), (4, 0));
        });
        let line = |id: &str, why: &str| (id.to_owned(), why.to_owned());
        assert_eq!(
            traced(&rig),
            [
                line("m1", "interrupted"),
                line("m2", "interrupted"),
                line("i1", "too-old"),
                line("m3", "too-old"),
                line("m4", "too-old"),
            ]
        );
    }

    /// With every place taken an Interrupt still gets in, in any session, and asking again adds no more.
    #[test]
    fn an_interrupt_gets_in_when_all_places_are_taken() {
        let rig = Rig::new("muse-full");
        tokio::task::LocalSet::new().block_on(&runtime(), async {
            let mut work = MuseWork::new();
            for n in 0..JOBS_MAX {
                work.start(&rig.env, line("m"), job(&rig, Some(n), 130_000));
            }
            work.start(&rig.env, line("i1"), job(&rig, None, 125_000));
            let session = SessionId::parse("s1").unwrap();
            for n in 0..JOBS_MAX {
                assert!(!work.is_queued(&session, &mid(n)));
                let receipt = read_receipt(&rig.sessions(), &conv(), &mid(n));
                assert_eq!(receipt, Some(Receipt::Refused), "{n}");
            }
            assert_eq!(work.open, JOBS_MAX);
            let other = |ago: i64| MuseJob {
                session: SessionId::parse("s2").unwrap(),
                ..job(&rig, None, ago)
            };
            work.start(&rig.env, line("i2"), other(124_000));
            work.start(&rig.env, line("i3"), other(123_000));
            assert_eq!(work.open, JOBS_MAX + 1);
            work.start(&rig.env, line("late"), job(&rig, Some(99), 122_000));
            for _ in 0..=JOBS_MAX {
                work.ended().await;
            }
            work.take_finished();
            assert_eq!(work.open, 0);
        });
        let ended: Vec<(String, String)> = traced(&rig).split_off(JOBS_MAX);
        let line = |id: &str, why: &str| (id.to_owned(), why.to_owned());
        assert_eq!(
            ended,
            [
                line("i2", "interrupted"),
                line("late", "busy"),
                line("i1", "too-old"),
                line("i3", "too-old"),
            ]
        );
    }

    #[test]
    fn another_pairing_gets_nothing_done() {
        let rig = Rig::new("muse-pairing");
        let paths = &rig.env.paths;
        let wanted = || still_wanted(paths, &job(&rig, Some(1), 0), rig.env.now());
        assert_eq!(wanted(), Err(NotDone::OtherPairing), "unpaired");
        let (c, at) = (&rig.config, paths.config());
        write_completed_config(&at, &c.url, &c.pairing_id, &c.pc_secret, &c.e2e_key, None).unwrap();
        assert_eq!(wanted(), Ok(()));
        let other = PairingId::parse("fedcba9876543210fedcba9876543210").unwrap();
        write_completed_config(&at, &c.url, &other, &c.pc_secret, &c.e2e_key, None).unwrap();
        assert_eq!(wanted(), Err(NotDone::OtherPairing));
    }
}
