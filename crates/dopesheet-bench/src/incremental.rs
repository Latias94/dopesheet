//! Shared fixtures for incremental editing, projection and prepared playback.

use dopesheet::curve::{Extrapolation, KeyTangent};
use dopesheet::eval::{
    CompiledCurvePlan, CompiledSubSequencePlan, EvalInterval, EvalPolicy, PlaybackScratch,
    SubSequenceBudgets,
};
use dopesheet::interaction::{Modifiers, PointerButton, TimelineInput, TimelineSession};
use dopesheet::model::preview::LocalEditIntent;
use dopesheet::model::{
    Clip, ClipTrack, CurveKey, CurveTrack, DiscreteTrack, TimelineDoc, TrackKind,
};
use dopesheet::transaction::HistoryStack;
use dopesheet::view::{
    TimelineViewSnapshot, UpdatedLayers, ViewMode, ViewOverlayInput, Viewport2D, YAxisMode,
    update_view_snapshot,
};
use dopesheet::{
    ChannelSelector, DocId, ExpandedRowIndex, FilterWorkspace, FrameRate, InstanceSelector, KeyId,
    LeaseId, LogicalSubSequenceBinding, PayloadId, SessionId, SubSequenceRef, SubSequenceResolver,
    Tick, TickRange, TopologyIndex, TrackId,
};

use crate::{SEC, build_dense_curve_track};

pub fn playing_studio() -> dopesheet_wasm::WasmStudio {
    let mut studio = crate::build_warm_wasm_studio();
    studio.set_loop_enabled(true).unwrap();
    studio.toggle_play();
    studio.step_playback(1. / 60.).unwrap();
    studio.update_snapshot().unwrap();
    studio
}

pub fn prepared_scratch(plan: &CompiledCurvePlan) -> PlaybackScratch {
    let mut scratch = PlaybackScratch::new();
    scratch.prepare(&plan.requirements()).unwrap();
    scratch
}

#[derive(Debug)]
pub struct KeyDrag {
    doc: TimelineDoc,
    targets: [(TrackId, Vec<KeyId>); 1],
}

impl KeyDrag {
    pub fn dense() -> Self {
        let mut doc = TimelineDoc::new(DocId(51));
        let curve = build_dense_curve_track(100_000, 100, Extrapolation::Hold);
        let key = curve.dense_to_key()[50_000];
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        Self {
            doc,
            targets: [(track, vec![key])],
        }
    }

    pub fn begin(&mut self) -> LeaseId {
        self.doc
            .begin_local_lease(SessionId(1), &self.targets, LocalEditIntent::default())
            .unwrap()
    }

    pub fn live(&mut self, lease: LeaseId, offset: i64) {
        move_key(&mut self.doc, lease, offset);
    }

    pub fn commit(&mut self, lease: LeaseId, history: &mut HistoryStack) {
        let prepared = self.doc.prepare_lease(lease).unwrap().into_inner().unwrap();
        let applied = self
            .doc
            .publish_prepared(prepared)
            .unwrap()
            .into_inner()
            .unwrap();
        history.record(applied, "drag").unwrap();
    }
}

fn move_key(doc: &mut TimelineDoc, lease: LeaseId, offset: i64) {
    doc.update_local_lease(lease, |_, key| {
        Ok(CurveKey {
            tick: Tick(key.begin.tick.0 + offset),
            ..key.begin
        })
    })
    .unwrap();
}

#[derive(Debug)]
pub struct GroupedRows {
    doc: TimelineDoc,
    topology: TopologyIndex,
    filter: FilterWorkspace,
    rows: ExpandedRowIndex,
}

impl GroupedRows {
    pub fn warm() -> Self {
        let mut doc = TimelineDoc::new(DocId(52));
        for _ in 0..8192 {
            let parent = doc.add_track(None, TrackKind::Group).unwrap();
            doc.add_track(Some(parent), TrackKind::Group).unwrap();
        }
        let mut scene = Self {
            topology: TopologyIndex::build(&doc),
            doc,
            filter: FilterWorkspace::default(),
            rows: ExpandedRowIndex::default(),
        };
        assert_eq!(scene.rebuild(), 16_384);
        scene
    }

    pub fn rebuild(&mut self) -> usize {
        self.filter.rebuild(
            &self.doc,
            &self.topology,
            &ViewOverlayInput::default(),
            &[],
            &mut self.rows,
        );
        self.rows.rows().len()
    }

    pub fn window(&self, scroll: f32) -> &[TrackId] {
        &self.rows.rows()[self.rows.visible_window(scroll, 800., 20.)]
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Trigger {
    Hover,
    Marquee,
    Scroll,
    CommittedPeer,
}

pub const TRIGGERS: [(Trigger, &str); 4] = [
    (Trigger::Hover, "hover"),
    (Trigger::Marquee, "marquee"),
    (Trigger::Scroll, "scroll_y"),
    (Trigger::CommittedPeer, "committed_peer"),
];

#[derive(Debug)]
pub struct Projection {
    doc: TimelineDoc,
    view: TimelineSession,
    snapshot: TimelineViewSnapshot,
    peer: Option<LeaseId>,
    alternate: bool,
}

impl Projection {
    pub fn warm(trigger: Trigger) -> Self {
        let mut doc = TimelineDoc::new(DocId(53));
        let mut curve = CurveTrack::default();
        let key = curve
            .insert_key(CurveKey::new(Tick(80), 0., KeyTangent::default()))
            .unwrap();
        curve
            .insert_key(CurveKey::new(Tick(170), 1., KeyTangent::default()))
            .unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let viewport = Viewport2D {
            time_spanned: 400.,
            canvas_px: (400., 280.),
            value_min: -3.,
            value_max: 3.,
            mode: ViewMode::Split {
                split_ratio: 0.5,
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        };
        let mut view = TimelineSession::new(SessionId(2), viewport);
        view.playback.playhead = Tick(-100).into();
        if matches!(trigger, Trigger::Marquee) {
            view.handle_input(
                &mut doc,
                TimelineInput::PointerDown {
                    pointer_px: (240., 90.),
                    modifiers: Modifiers::default(),
                    button: PointerButton::Primary,
                },
            )
            .unwrap();
        }
        let peer = matches!(trigger, Trigger::CommittedPeer).then(|| {
            doc.begin_local_lease(
                SessionId(1),
                &[(track, vec![key])],
                LocalEditIntent::default(),
            )
            .unwrap()
        });
        let mut scene = Self {
            doc,
            view,
            peer,
            snapshot: TimelineViewSnapshot::default(),
            alternate: false,
        };
        for _ in 0..4 {
            scene.advance(trigger);
            scene.update();
        }
        scene
    }

    pub fn advance(&mut self, trigger: Trigger) {
        self.alternate = !self.alternate;
        match trigger {
            Trigger::Scroll => {
                self.view.viewport.scroll_y_px = if self.alternate { 7. } else { 0. }
            }
            Trigger::CommittedPeer => move_key(
                &mut self.doc,
                self.peer.unwrap(),
                if self.alternate { 1 } else { 2 },
            ),
            Trigger::Hover | Trigger::Marquee => {
                let pointer_px = match (trigger, self.alternate) {
                    (Trigger::Hover, true) => (80., 40.),
                    (Trigger::Hover, false) => (140., 64.),
                    (_, true) => (250., 95.),
                    (_, false) => (260., 98.),
                };
                self.view
                    .handle_input(
                        &mut self.doc,
                        TimelineInput::PointerMove {
                            pointer_px,
                            modifiers: Modifiers::default(),
                        },
                    )
                    .unwrap();
            }
        }
    }

    pub fn update(&mut self) -> UpdatedLayers {
        update_view_snapshot(&mut self.doc, &self.view, &mut self.snapshot).unwrap()
    }
}

#[derive(Debug)]
pub struct NestedScene {
    docs: [TimelineDoc; 3],
    curve: TrackId,
}

impl SubSequenceResolver for NestedScene {
    fn resolve(&self, reference: SubSequenceRef) -> Option<&TimelineDoc> {
        self.docs
            .iter()
            .find(|doc| doc.doc_id().0 == reference.target_key.0)
    }
}

impl NestedScene {
    pub fn build() -> Self {
        let mut docs = [1, 2, 3].map(|id| TimelineDoc::new(DocId(id)));
        for doc in &mut docs[..2] {
            let track = doc
                .add_track(None, TrackKind::Clip(ClipTrack::default()))
                .unwrap();
            let clip = Clip::new(
                TickRange::try_new(Tick::ZERO, Tick(4 * SEC)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                PayloadId(doc.doc_id().0 + 1),
            )
            .unwrap();
            doc.add_clip(track, clip).unwrap();
        }
        let curve = docs[2]
            .add_track(
                None,
                TrackKind::Curve(build_dense_curve_track(128, 4, Extrapolation::Hold)),
            )
            .unwrap();
        let mut events = DiscreteTrack::default();
        for i in 1..=8 {
            events
                .insert_key(Tick(i * SEC / 4), PayloadId(i as u64))
                .unwrap();
        }
        docs[2]
            .add_track(None, TrackKind::Discrete(events))
            .unwrap();
        Self { docs, curve }
    }

    pub fn compile(&self) -> CompiledSubSequencePlan<'_> {
        let root = &self.docs[0];
        let binding = LogicalSubSequenceBinding {
            instance: InstanceSelector::AnyInstance,
            channel: ChannelSelector::ScopedTrack {
                doc: self.docs[2].doc_id(),
                track: self.curve,
            },
            output_slot: 0,
        };
        CompiledSubSequencePlan::compile(
            root,
            self,
            root.root_tracks(),
            &[binding],
            EvalPolicy::playback(),
            SubSequenceBudgets {
                max_hits: 16,
                ..Default::default()
            },
        )
        .unwrap()
    }

    pub fn interval() -> EvalInterval {
        EvalInterval {
            delta: Tick(2 * SEC).into(),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_batch_eval_scene;
    use dopesheet::eval::{CompiledCurveBatch, PlaybackParams};

    fn assert_zero(name: &str, action: impl FnOnce()) {
        let stats = allocation_counter::measure(action);
        println!("{name}: {} B", stats.bytes_total);
        assert_eq!((stats.count_total, stats.bytes_total), (0, 0), "{name}");
    }

    #[test]
    fn local_drag_budget() {
        let mut drag = KeyDrag::dense();
        let lease = drag.begin();
        assert_zero("live", || {
            for offset in 1..=8 {
                drag.live(lease, offset);
            }
        });
        let mut history = HistoryStack::default();
        let stats = allocation_counter::measure(|| drag.commit(lease, &mut history));
        println!("commit_record: {} B", stats.bytes_total);
        assert!(stats.bytes_total < 64 * 1024, "{stats:?}");
    }

    #[test]
    fn workspace_drag_release_budget() {
        let mut workspace = dopesheet::DopesheetWorkspace::from_doc(
            KeyDrag::dense().doc,
            Viewport2D {
                time_min: Tick(50 * SEC - SEC / 50).into(),
                time_spanned: SEC as f64 / 25.,
                canvas_px: (1200., 300.),
                ..Default::default()
            },
        )
        .unwrap();
        let key = workspace.rebuild_snapshot().unwrap().dopesheet_keys[10];
        let modifiers = Modifiers::default();
        let button = PointerButton::Primary;
        let pointer_px = (key.x_px + 12., key.row_y_px);
        workspace
            .dispatch_input(TimelineInput::PointerDown {
                pointer_px: (key.x_px, key.row_y_px),
                button,
                modifiers,
            })
            .unwrap();
        workspace
            .dispatch_input(TimelineInput::PointerMove {
                pointer_px,
                modifiers,
            })
            .unwrap();
        assert!(workspace.doc().preview().active_lease().is_some());
        let stats = allocation_counter::measure(|| {
            let out = workspace
                .dispatch_input(TimelineInput::PointerUp {
                    pointer_px,
                    button,
                    modifiers,
                })
                .unwrap();
            assert!(out.changes.document_changed && !out.capture_active());
        });
        assert_eq!(workspace.history().undo_len(), 1);
        println!("workspace_release: {} B", stats.bytes_total);
        assert!(stats.bytes_total < 64 * 1024, "{stats:?}");
    }

    #[test]
    fn wasm_studio_drag_release_budget() {
        let bytes = dopesheet::binary::encode_doc(&KeyDrag::dense().doc).unwrap();
        let mut studio = dopesheet_wasm::WasmStudio::new_studio_demo(1200., 400.);
        studio.load_dsbin(&bytes, bytes.len() as f64).unwrap();
        studio.set_view_mode(0.).unwrap();
        // Zoom about the midpoint until the middle two keys are individually pickable.
        for _ in 0..2 {
            studio
                .wheel(600., 54., 0., -400., false, true, false)
                .unwrap();
        }
        let frame = studio.rebuild_snapshot().unwrap();
        assert_eq!(frame.max_track_keys, 100_000);
        assert!(frame.keys > 2);
        // The centered keys straddle x=600. Move the right key into the gap.
        assert!(
            studio
                .pointer_down(613., 54., 0., false, false, false)
                .unwrap()
        );
        assert!(studio.pointer_move(601., 54., false, false, false).unwrap());
        let stats = allocation_counter::measure(|| {
            assert!(
                studio
                    .pointer_up(601., 54., 0., false, false, false)
                    .unwrap()
            );
        });
        assert!(studio.undo().unwrap());
        println!("studio_release: {} B", stats.bytes_total);
        assert!(stats.bytes_total < 64 * 1024, "{stats:?}");
    }

    #[test]
    fn grouped_scroll_budget() {
        let mut scene = GroupedRows::warm();
        assert_zero("grouped rebuild + scroll", || {
            assert_eq!(scene.rebuild(), 16_384);
            for (scroll, first) in [(0., 0), (10_000., 500), (326_880., 16_344)] {
                assert_eq!(scene.window(scroll), &scene.rows.rows()[first..first + 40]);
            }
        });
    }

    #[test]
    fn incremental_projection_budget() {
        for (trigger, name) in TRIGGERS {
            let mut scene = Projection::warm(trigger);
            let expected = UpdatedLayers {
                overlay: !matches!(trigger, Trigger::CommittedPeer),
                geometry: matches!(trigger, Trigger::Scroll | Trigger::Hover),
                rows: matches!(trigger, Trigger::Scroll),
                ..Default::default()
            };
            for _ in 0..2 {
                scene.advance(trigger);
                assert_zero(name, || assert_eq!(scene.update(), expected, "{name}"));
                assert_eq!(
                    scene.snapshot.identity.unwrap().preview_seq,
                    scene.doc.preview_seq()
                );
            }
        }
        let mut studio = playing_studio();
        for _ in 0..2 {
            studio.step_playback(1. / 60.).unwrap();
            assert_zero("wasm_update_snapshot", || {
                studio.update_snapshot().unwrap();
                assert_eq!(studio.dirty_layers_mask(), 1 << 4);
            });
        }
    }

    #[test]
    fn retained_static_content_revision_playhead_zero_alloc() {
        let mut studio = playing_studio();
        let retained = |s: &dopesheet_wasm::WasmStudio| {
            (
                s.snapshot_instance_id(),
                s.static_content_revision(),
                s.non_playhead_revision(),
                s.storage_revision(),
                s.rows_revision(),
                s.header_rows_revision(),
            )
        };
        let before = retained(&studio);
        let mut playhead = studio.playhead_revision();
        assert_zero("retained playback at 60 Hz", || {
            for _ in 0..60 {
                studio.step_playback(1. / 60.).unwrap();
                studio.update_snapshot().unwrap();
                assert_eq!(studio.dirty_layers_mask(), 1 << 4);
                assert_eq!(retained(&studio), before);
                assert!(studio.playhead_revision() > playhead);
                playhead = studio.playhead_revision();
            }
        });
    }

    #[test]
    fn retained_row_ranges_pane_query_and_history_iter_zero_alloc() {
        use dopesheet::{
            DopesheetWorkspace, OutlinerCommand,
            model::TrackFlags,
            transaction::{EditDelta, EditOp},
        };
        let mut doc = TimelineDoc::new(DocId(54));
        let group = doc.add_track(None, TrackKind::Group).unwrap();
        let curve_a = build_dense_curve_track(5, 8, Extrapolation::Hold);
        let expected_a = curve_a.dense_to_key().to_vec();
        let track_a = doc
            .add_track(Some(group), TrackKind::Curve(curve_a))
            .unwrap();
        let curve_b = build_dense_curve_track(9, 8, Extrapolation::Hold);
        let expected_b = curve_b.dense_to_key().to_vec();
        let track_b = doc
            .add_track(Some(group), TrackKind::Curve(curve_b))
            .unwrap();
        let mut viewport = Viewport2D::default();
        viewport.time_spanned = (10 * SEC) as f64;
        viewport.canvas_px = (
            800.,
            viewport.layout.ruler_height_px + viewport.layout.row_height_px * 1.5,
        );
        // Scroll past row 0 (group) so visible_rows starts at row_index == 1.
        viewport.scroll_y_px = viewport.layout.row_height_px;
        let mut workspace = DopesheetWorkspace::from_doc(doc, viewport).unwrap();
        for flag in [TrackFlags::MUTE, TrackFlags::SOLO] {
            workspace
                .execute_outliner_command(OutlinerCommand::ToggleFlag {
                    track: track_a,
                    flag,
                })
                .unwrap();
        }
        workspace.undo().unwrap().unwrap();
        workspace.rebuild_snapshot().unwrap();
        let check_rows =
            |workspace: &mut DopesheetWorkspace, keys_a: &[KeyId], keys_b: &[KeyId]| {
                assert!(!workspace.reconcile_viewport().unwrap());
                let pane = workspace.pane_query().unwrap();
                assert_eq!(pane.row_count(), 3);
                assert_eq!(pane.parent_of(track_a), Some(group));
                assert_eq!(pane.parent_of(track_b), Some(group));
                let snapshot = workspace.snapshot();
                assert_eq!(snapshot.visible_rows.len(), 2);
                assert_eq!(snapshot.visible_rows[0].row_index, 1);
                assert_eq!(snapshot.visible_rows[1].row_index, 2);
                for (index, row) in snapshot.visible_rows.iter().enumerate() {
                    assert_eq!(
                        pane.track_at_row(row.row_index as usize),
                        Some(row.track_id)
                    );
                    let ranges = snapshot.row_ranges(index).unwrap();
                    let keys = snapshot.row_dopesheet_keys(index);
                    assert_eq!(keys, &snapshot.dopesheet_keys[ranges.dopesheet_keys]);
                    let expected = if row.track_id == track_a {
                        keys_a
                    } else {
                        keys_b
                    };
                    assert_eq!(keys.len(), expected.len());
                    for (rendered, &id) in keys.iter().zip(expected) {
                        assert_eq!(rendered.key_id, id);
                        assert_eq!(rendered.row_index, row.row_index);
                    }
                }
                let entries = workspace.history().entries_iter();
                assert_eq!(entries.len(), 2);
                for (index, entry) in entries.enumerate() {
                    assert_eq!(entry.position, index + 1);
                    assert_eq!(entry.applied, index == 0);
                    assert_eq!(entry.label, "Toggle track flag");
                }
            };
        check_rows(&mut workspace, &expected_a, &expected_b);
        assert_zero("retained rows and history", || {
            for _ in 0..60 {
                check_rows(&mut workspace, &expected_a, &expected_b);
            }
        });

        // Verify post-edit storage rebase refreshes row_ranges accurately.
        let storage_before = workspace.snapshot().layer_revisions.storage;
        let delta = EditDelta::new(
            workspace.doc(),
            vec![EditOp::RemoveCurveKey {
                track: track_a,
                id: expected_a[2],
            }],
        );
        workspace.apply_edit(&delta, "Remove key").unwrap();
        workspace.update_snapshot().unwrap();
        assert!(workspace.snapshot().layer_revisions.storage > storage_before);
        let updated_a: Vec<_> = expected_a
            .iter()
            .copied()
            .filter(|&id| id != expected_a[2])
            .collect();
        let snapshot = workspace.snapshot();
        assert_eq!(snapshot.row_dopesheet_keys(0).len(), updated_a.len());
        assert_eq!(snapshot.row_dopesheet_keys(1).len(), expected_b.len());
        for (rendered, &id) in snapshot.row_dopesheet_keys(0).iter().zip(&updated_a) {
            assert_eq!(rendered.key_id, id);
        }
    }

    #[test]
    fn prepared_readers_match_batch() {
        let (doc, requests, base) = build_batch_eval_scene(4096, 4096, 8, false, false);
        let plan = CompiledCurvePlan::compile(&doc, &requests, base.len()).unwrap();
        let mut batch = CompiledCurveBatch::new();
        batch.compile(&doc, &requests, base.len()).unwrap();
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for frame in [1, 2] {
                let time = Tick(frame * SEC / 60).into();
                let mut expected = base.clone();
                batch.evaluate(&doc, time, &base, &mut expected).unwrap();
                let (doc, plan, base, ready) = (&doc, &plan, &base, &ready);
                scope.spawn(move || {
                    let mut scratch = prepared_scratch(plan);
                    let mut out = base.clone();
                    ready.wait();
                    assert_zero("prepared_plan", || {
                        plan.evaluate(doc, PlaybackParams::new(time), &mut scratch, base, &mut out)
                            .unwrap();
                    });
                    assert!(
                        out.iter()
                            .zip(expected)
                            .all(|(a, b)| a.to_bits() == b.to_bits())
                    );
                });
            }
        });
    }

    #[test]
    fn nested_workspace_budget() {
        let scene = NestedScene::build();
        let plan = scene.compile();
        let mut workspace = plan.workspace().unwrap();
        let mut out = [0.];
        let mut sample = || {
            plan.evaluate_curves(Tick(SEC).into(), &[42.], &mut out, &mut workspace)
                .unwrap();
            assert!(out[0].abs() < 2.);
            let events = plan
                .sample_events(NestedScene::interval(), &mut workspace)
                .unwrap();
            assert_eq!(events.len(), 8);
            assert_eq!(events[0].instance_path.clips().len(), 2);
        };
        sample();
        assert_zero("nested curves + events", sample);
    }
}
