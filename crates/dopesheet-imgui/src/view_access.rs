use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::{InputOutcome, PlaybackController, TimelineInput, TimelineSession};
use dopesheet::model::{TimelineDoc, TrackEntry, TrackFlags};
use dopesheet::nle::PlanResult;
use dopesheet::transaction::{EditDelta, EditOutcome, HistoryStack};
use dopesheet::view::TimelineViewSnapshot;
use dopesheet::{
    DocId, DopesheetWorkspace, HistoryHeadId, InstanceId, MultiViewHost, TimelinePaneView, TrackId,
};

/// Routes shared widget code through the facade that owns each view's edits and transport.
pub(crate) enum ViewAccess<'a> {
    Workspace(&'a mut DopesheetWorkspace),
    Pane(&'a mut MultiViewHost, &'a mut TimelinePaneView),
}

impl ViewAccess<'_> {
    pub(crate) fn doc(&self) -> &TimelineDoc {
        match self {
            Self::Workspace(ws) => ws.doc(),
            Self::Pane(host, _) => host.doc(),
        }
    }

    pub(crate) fn session(&self) -> &TimelineSession {
        match self {
            Self::Workspace(ws) => ws.session(),
            Self::Pane(_, pane) => pane.session(),
        }
    }

    pub(crate) fn session_mut(&mut self) -> &mut TimelineSession {
        match self {
            Self::Workspace(ws) => ws.session_mut(),
            Self::Pane(_, pane) => pane.session_mut(),
        }
    }

    pub(crate) fn set_playback(&mut self, playback: PlaybackController) {
        if let Self::Pane(host, _) = self {
            host.playback = playback;
        }
        self.session_mut().playback = playback;
    }

    pub(crate) fn snapshot(&self) -> &TimelineViewSnapshot {
        match self {
            Self::Workspace(ws) => ws.snapshot(),
            Self::Pane(_, pane) => pane.snapshot(),
        }
    }

    pub(crate) fn rebuild_snapshot(&mut self) -> Result<()> {
        match self {
            Self::Workspace(ws) => ws.rebuild_snapshot()?,
            Self::Pane(host, pane) => pane.rebuild_snapshot(host)?,
        };
        Ok(())
    }

    pub(crate) fn handle_input(&mut self, input: TimelineInput) -> PlanResult<InputOutcome> {
        match self {
            Self::Workspace(ws) => ws.handle_input(input),
            Self::Pane(host, pane) => {
                let mut outcome = pane.handle_input(host, input)?;
                if outcome.commit_proposal.is_some() || outcome.nle_plan.is_some() {
                    host.apply_input_outcome(pane, &mut outcome)?;
                }
                Ok(outcome)
            }
        }
    }

    pub(crate) fn history(&self) -> &HistoryStack {
        match self {
            Self::Workspace(ws) => ws.history(),
            Self::Pane(host, _) => host.history(),
        }
    }

    pub(crate) fn undo(&mut self) -> Result<bool> {
        Ok(match self {
            Self::Workspace(ws) => ws.undo()?,
            Self::Pane(host, pane) => {
                let receipt = host.undo()?;
                pane.sync_session(host)?;
                receipt
            }
        }
        .is_some())
    }

    pub(crate) fn redo(&mut self) -> Result<bool> {
        Ok(match self {
            Self::Workspace(ws) => ws.redo()?,
            Self::Pane(host, pane) => {
                let receipt = host.redo()?;
                pane.sync_session(host)?;
                receipt
            }
        }
        .is_some())
    }

    pub(crate) fn apply_edit(&mut self, delta: &EditDelta, label: &str) -> Result<()> {
        match self {
            Self::Workspace(ws) => ws.apply_edit(delta, label),
            Self::Pane(host, pane) => {
                let receipt = host.apply_edit(delta, label)?;
                if !receipt.track_survivor_map.is_empty() {
                    pane.session_mut()
                        .selection
                        .apply_track_survivor_map(&receipt.track_survivor_map);
                }
                pane.sync_session(host)
            }
        }
    }

    pub(crate) fn apply_outcome(&mut self, outcome: EditOutcome, label: &str) -> Result<bool> {
        let Some(delta) = outcome.into_delta() else {
            return Ok(false);
        };
        self.apply_edit(&delta, label)?;
        Ok(true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DocumentStamp {
    doc_id: DocId,
    instance_id: InstanceId,
    history_head: HistoryHeadId,
}

impl DocumentStamp {
    pub(crate) fn new(doc: &TimelineDoc) -> Self {
        Self {
            doc_id: doc.doc_id(),
            instance_id: doc.instance_id(),
            history_head: doc.history_head(),
        }
    }

    pub(crate) fn validate(self, doc: &TimelineDoc) -> Result<()> {
        let current = Self::new(doc);
        if current.doc_id != self.doc_id {
            return Err(CoreError::DocumentMismatch {
                expected: current.doc_id,
                actual: self.doc_id,
            });
        }
        if current.history_head != self.history_head {
            return Err(CoreError::HistoryHeadMismatch {
                expected: current.history_head,
                actual: self.history_head,
            });
        }
        if current.instance_id != self.instance_id {
            return Err(CoreError::InstanceMismatch {
                expected: current.instance_id,
                actual: self.instance_id,
            });
        }
        Ok(())
    }
}

pub(crate) fn unlocked_track(doc: &TimelineDoc, track: TrackId) -> Result<&TrackEntry> {
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    if entry.properties().flags.contains(TrackFlags::LOCKED)
        || doc.ancestors_of(track).any(|ancestor| {
            doc.track(ancestor)
                .is_some_and(|entry| entry.properties().flags.contains(TrackFlags::LOCKED))
        })
    {
        return Err(CoreError::EditRejected("track or ancestor is locked"));
    }
    Ok(entry)
}
