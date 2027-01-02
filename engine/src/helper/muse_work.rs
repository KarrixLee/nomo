//! Phone messages and Interrupts for Muse Code, off the helper's own thread and out of the drain's way
//! (`agents/muse/control.rs`): one of them may take 18 seconds when Muse does not answer, and the next phone
//! command must not wait for that. Two for the same session keep their order.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::Value;
use tokio::sync::{Mutex, mpsc};

use super::run::HelperEnv;
use crate::agents::Agent;
use crate::agents::muse::control::{self, Act, NotDone};
use crate::agents::muse::msp::Muse;
use crate::base::clock::UnixMillis;
use crate::base::json::{JsonObject, set_key};
use crate::base::paths::process_env;
use crate::base::program::find_program;
use crate::session::marker::{MessageId, Receipt, write_receipt};
use crate::session::{ConversationId, SessionId};

/// Jobs started and not yet reported, at most. One past it is refused, honestly.
const JOBS_MAX: usize = 16;

/// One thing to do in a live session.
#[derive(Debug)]
pub struct MuseJob {
    pub session: SessionId,
    pub act: Act,
    /// The message whose receipt tells the phone what became of it.
    pub message: Option<(ConversationId, MessageId)>,
}

/// BOUND: [`JOBS_MAX`] jobs; `order` keeps an entry only while a job of that session runs.
#[derive(Debug)]
pub struct MuseWork {
    order: HashMap<SessionId, Rc<Mutex<()>>>,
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

    /// Do `job` in the background. `line` is the command's trace line so far: it is finished and written when
    /// the job is.
    pub fn start(&mut self, env: &HelperEnv, mut line: JsonObject, job: MuseJob, now: UnixMillis) {
        let sessions = env.paths.sessions_dir();
        // Cloned on purpose: the job outlives this drain on its own local task.
        let (trace, clock) = (env.trace.clone(), env.seams.clock);
        if self.open >= JOBS_MAX {
            report(&mut line, &sessions, &job, Err(NotDone::Busy));
            trace.write(clock.now(), &line);
            // Its receipt goes out with the jobs that are still open.
            if self.refused.len() < JOBS_MAX {
                self.refused.extend(job.message.map(|_| job.session));
            }
            return;
        }
        self.open += 1;
        let order = Rc::clone(self.order.entry(job.session.clone()).or_default());
        let tell = self.tell.clone();
        let folder = env.paths.root().to_path_buf();
        drop(tokio::task::spawn_local(async move {
            let _turn = order.lock().await;
            let result = perform(folder, job.session.clone(), job.act.clone(), now).await;
            report(&mut line, &sessions, &job, result);
            trace.write(clock.now(), &line);
            // Room for every open job: this never waits.
            let _ = tell.send(job.session).await;
        }));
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
        let program = find_program("muse", &process_env).map_err(|_| NotDone::NotAttachable)?;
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
