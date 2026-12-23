//! Controls shared by a single-pane workspace and a borrowed pane editor.
use super::{
    ApplyReceipt, DopesheetWorkspace, EditDelta, EditOutcome, KeyClipboard, KeyId, MultiViewHost,
    Result, SessionId, TimelineEditor, TrackId, Viewport2D,
};
use crate::{
    ClipFieldEdit, ClipId, CoalesceKey, KeyFieldEdit, KeyMap, MarkerFieldEdit, MarkerId,
    RowHeightPolicy, time::ruler::RulerMode, view::ViewMode,
};

impl DopesheetWorkspace {
    fn parts(&self) -> (&MultiViewHost, SessionId) {
        (&self.host, self.id)
    }
}

macro_rules! pane_controls {
    ($ty:ty) => {
        impl $ty {
            pub fn mutate_viewport(
                &mut self,
                mutate: impl FnOnce(&mut Viewport2D),
            ) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.mutate_viewport(id, mutate)
            }
            pub fn set_view_mode(&mut self, mode: ViewMode) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_view_mode(id, mode)
            }
            pub fn set_ruler_mode(&mut self, mode: RulerMode) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_ruler_mode(id, mode)
            }
            pub fn set_retime_cage_enabled(&mut self, enabled: bool) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_retime_cage_enabled(id, enabled)
            }
            pub fn set_row_height_policy(
                &mut self,
                policy: RowHeightPolicy,
                anchor_y_px: Option<f32>,
            ) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_row_height_policy(id, policy, anchor_y_px)
            }
            pub fn set_track_row_height(
                &mut self,
                track: TrackId,
                height_px: Option<f32>,
                anchor_y_px: Option<f32>,
            ) -> Result<bool> {
                let (host, id) = self.parts_mut();
                host.set_track_row_height(id, track, height_px, anchor_y_px)
            }
            pub fn set_key_map(&mut self, key_map: KeyMap) -> Result<()> {
                let (host, id) = self.parts_mut();
                host.set_key_map(id, key_map)
            }
            pub fn clipboard(&self) -> Option<&KeyClipboard> {
                self.parts().0.clipboard()
            }
            pub fn set_clipboard(&mut self, clipboard: Option<KeyClipboard>) {
                self.parts_mut().0.set_clipboard(clipboard);
            }
            pub fn break_history_coalescing(&mut self) {
                self.parts_mut().0.break_history_coalescing();
            }
            pub fn apply_edit_coalesced(
                &mut self,
                delta: &EditDelta,
                label: &str,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_edit_from_coalesced(id, delta, label, coalesce)
            }
            pub fn apply_outcome_coalesced(
                &mut self,
                outcome: EditOutcome,
                label: &str,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_outcome_from_coalesced(id, outcome, label, coalesce)
            }
            /// Check the supplied origin against this editor's bound pane.
            pub fn apply_edit_from_coalesced(
                &mut self,
                origin: SessionId,
                delta: &EditDelta,
                label: &str,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                self.check_origin(origin)?;
                self.apply_edit_coalesced(delta, label, coalesce)
            }

            /// Check the supplied origin against this editor's bound pane.
            pub fn apply_outcome_from_coalesced(
                &mut self,
                origin: SessionId,
                outcome: EditOutcome,
                label: &str,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                self.check_origin(origin)?;
                self.apply_outcome_coalesced(outcome, label, coalesce)
            }

            fn check_origin(&self, origin: SessionId) -> Result<()> {
                if self.parts().1 != origin {
                    return Err(crate::CoreError::InvalidHandle("timeline pane"));
                }
                Ok(())
            }

            pub fn apply_key_field_edit(
                &mut self,
                track: TrackId,
                key: KeyId,
                edit: KeyFieldEdit,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_key_field_edit(id, track, key, edit, coalesce)
            }
            pub fn apply_clip_field_edit(
                &mut self,
                clip: ClipId,
                edit: ClipFieldEdit,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_clip_field_edit(id, clip, edit, coalesce)
            }
            pub fn apply_marker_field_edit(
                &mut self,
                marker: MarkerId,
                edit: MarkerFieldEdit,
                coalesce: Option<CoalesceKey>,
            ) -> Result<Option<ApplyReceipt>> {
                let (host, id) = self.parts_mut();
                host.apply_marker_field_edit(id, marker, edit, coalesce)
            }
        }
    };
}

pane_controls!(DopesheetWorkspace);
pane_controls!(TimelineEditor<'_>);
