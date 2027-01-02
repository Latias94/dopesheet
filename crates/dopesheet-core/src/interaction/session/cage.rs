use super::{RetimeCageBounds, Tick, TimelineDoc, TimelineSession};

impl TimelineSession {
    /// Shared by input and projection, including direct public selection or filter edits.
    pub(crate) fn refresh_cage(&self, doc: &TimelineDoc) {
        let deps = self.cage_dependencies(doc);
        if self.cage_dependencies.get() != Some(deps) {
            let mut logical = self.cage_logical.borrow_mut();
            logical.times = None;
            logical.values.clear();
            if self.retime_cage_enabled && self.selection.keys.len() >= 2 {
                let rows = self.indexed_rows(doc).ok();
                logical.keys.clear();
                logical.keys.extend_from_slice(&self.selection.keys);
                logical.keys.sort_unstable();
                logical.keys.dedup();
                let mut count = 0;
                let mut min = Tick::MAX;
                let mut max = Tick::MIN;
                for i in 0..logical.keys.len() {
                    let (track, key) = logical.keys[i];
                    let eligible = if let Some(rows) = &rows {
                        rows.expanded.row_of_track(track).is_some()
                            && rows
                                .topology
                                .get(track)
                                .is_some_and(|node| !node.effective_locked)
                    } else {
                        super::editable(doc, track)
                            && self.geometry(doc).rows().any(|(id, _)| id == track)
                    };
                    if !eligible {
                        continue;
                    }
                    let Ok(curve) = doc.curve_track(track) else {
                        if self.viewport.pane_y_ranges().dopesheet.is_some()
                            && let Some(tick) = crate::interaction::geometry::key_tick(
                                doc,
                                track,
                                key,
                                self.read_view(),
                            )
                        {
                            count += 1;
                            min = min.min(tick);
                            max = max.max(tick);
                        }
                        continue;
                    };
                    let Some(index) = curve.dense_index(key) else {
                        continue;
                    };
                    let point = match doc.resolve_curve_track(track, self.read_view()) {
                        Ok(crate::model::preview::ResolvedCurveTrack::Preview(preview)) => preview
                            .gesture_keys()
                            .get(index)
                            .filter(|point| point.id == key)
                            .or_else(|| preview.gesture_keys().iter().find(|point| point.id == key))
                            .map(|point| point.current),
                        _ => curve.key(key),
                    };
                    let Some(point) = point else { continue };
                    count += 1;
                    min = min.min(point.tick);
                    max = max.max(point.tick);
                    if let Some((id, lo, hi)) = logical.values.last_mut()
                        && *id == track
                    {
                        *lo = lo.min(point.value);
                        *hi = hi.max(point.value);
                    } else {
                        logical.values.push((track, point.value, point.value));
                    }
                }
                logical.times = (count >= 2).then_some((min, max));
            }
            self.cage_dependencies.set(Some(deps));
            self.cage_screen.set(None);
        }
        if self.cage_screen.get() != Some(self.viewport) {
            let logical = self.cage_logical.borrow();
            self.cage.set(logical.times.map(|(min_tick, max_tick)| {
                let geometry = self.geometry(doc).with_resolved_axis();
                let overlay = self.overlay_input();
                let mut min = f64::INFINITY;
                let mut max = f64::NEG_INFINITY;
                for &(track, lo, hi) in &logical.values {
                    let axis = geometry.axis(
                        track,
                        overlay.track_extremum_lock(track).or(overlay.extremum_lock),
                    );
                    min = min.min(axis.display(lo));
                    max = max.max(axis.display(hi));
                }
                let pivot_tick = if let Some(super::Gesture::Curve(drag)) = self.gesture.as_ref()
                    && let super::CurveAction::Cage { bounds, .. } = drag.action
                {
                    bounds.pivot_tick
                } else {
                    match self.retime_pivot_mode {
                        super::RetimePivotMode::OppositeEdge
                        | super::RetimePivotMode::SelectionCenter => {
                            Tick(i64::midpoint(min_tick.0, max_tick.0))
                        }
                        super::RetimePivotMode::Playhead => self.playback.playhead().floor_tick(),
                        super::RetimePivotMode::Custom(tick) => tick,
                    }
                };
                RetimeCageBounds {
                    min_tick,
                    max_tick,
                    min_val: min.is_finite().then_some(min),
                    max_val: max.is_finite().then_some(max),
                    pivot_tick,
                }
            }));
            self.cage_screen.set(Some(self.viewport));
        }
    }
}
