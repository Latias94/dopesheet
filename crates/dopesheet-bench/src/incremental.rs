//! Shared fixtures for incremental editing, projection and prepared playback.

use dopesheet::curve::{Extrapolation, KeyTangent};
use dopesheet::eval::{
    CompiledCurvePlan, CompiledSubSequencePlan, EvalInterval, EvalPolicy, PlaybackScratch,
    SubSequenceBudgets,
};
use dopesheet::interaction::{Modifiers, PointerButton, TimelineInput, TimelineSession};
use dopesheet::model::preview::{LocalEditIntent, ReadView};
use dopesheet::model::{
    Clip, ClipTrack, CurveKey, CurveTrack, DiscreteTrack, TimelineDoc, TrackKind,
};
use dopesheet::transaction::HistoryStack;
use dopesheet::view::{
    DenseCurveOutput, TimelineViewSnapshot, UpdatedLayers, ViewMode, ViewOverlayInput, Viewport2D,
    YAxisMode, build_view_snapshot, update_view_snapshot,
};
use dopesheet::{
    ChannelSelector, DocId, ExpandedRowIndex, FilterWorkspace, FrameRate, HoverTarget,
    InstanceSelector, KeyId, LeaseId, LogicalSubSequenceBinding, PayloadId, SessionId,
    SubSequenceRef, SubSequenceResolver, Tick, TickRange, TopologyIndex, TrackId,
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
        view.playback_mut().seek(Tick(-100).into());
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

/// Force a full projection while retaining the envelope tree and snapshot capacity.
#[derive(Debug)]
pub struct RawGraph {
    doc: TimelineDoc,
    viewport: Viewport2D,
    snapshot: TimelineViewSnapshot,
}

impl RawGraph {
    pub fn mocap(output: DenseCurveOutput) -> Self {
        let mut doc = TimelineDoc::new(DocId(59));
        doc.add_track(
            None,
            TrackKind::Curve(build_dense_curve_track(100_000, 10, Extrapolation::Hold)),
        )
        .unwrap();
        Self::warm(doc, output)
    }

    pub fn many_tracks(offscreen_percent: usize) -> Self {
        const TRACKS: usize = 2_000;
        let mut doc = TimelineDoc::new(DocId(60));
        assert!(offscreen_percent <= 100);
        for i in 0..TRACKS {
            let mut curve = CurveTrack::default();
            let offset = if i % 100 < offscreen_percent { 10. } else { 0. };
            for t in 0..=10 {
                let value = offset + if t % 2 == 0 { -0.5 } else { 0.5 };
                curve
                    .insert_key(CurveKey::new(Tick(t * SEC), value, KeyTangent::default()))
                    .unwrap();
            }
            let id = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
            // Populate the root bounds used by Raw mode's whole-curve rejection.
            doc.query_curve_range_bounds(
                id,
                ReadView::Committed,
                Tick::ZERO.into(),
                Tick(10 * SEC).into(),
            )
            .unwrap()
            .unwrap();
        }
        let scene = Self::warm(doc, DenseCurveOutput::Polyline);
        let visible = TRACKS * (100 - offscreen_percent) / 100;
        assert_eq!(scene.snapshot.graph_keys.len(), 11 * visible);
        assert_eq!(scene.snapshot.curve_segments.len(), 10 * visible);
        scene
    }

    fn warm(doc: TimelineDoc, dense_curve_output: DenseCurveOutput) -> Self {
        let mut scene = Self {
            doc,
            viewport: Viewport2D {
                time_spanned: (10 * SEC) as f64,
                canvas_px: (1200., 480.),
                value_min: -1.,
                value_max: 1.,
                mode: ViewMode::GraphEditor {
                    y_mode: YAxisMode::Raw,
                },
                dense_curve_output,
                ..Default::default()
            },
            snapshot: TimelineViewSnapshot::default(),
        };
        scene.rebuild();
        scene
    }

    pub fn rebuild(&mut self) -> &TimelineViewSnapshot {
        build_view_snapshot(
            &mut self.doc,
            ReadView::Committed,
            &self.viewport,
            &ViewOverlayInput::default(),
            &mut self.snapshot,
        )
        .unwrap();
        &self.snapshot
    }
}

/// Hit-test the sheet while retaining all 10,000 curves in the graph.
#[derive(Debug)]
pub struct HoverScene {
    scene: Projection,
    points: [((f32, f32), HoverTarget); 3],
    next: usize,
}

impl HoverScene {
    pub fn warm() -> Self {
        use dopesheet::model::{Marker, MarkerTrack};
        let mut scene = Projection::warm(Trigger::Hover);
        let doc = &mut scene.doc;
        let track = doc.root_tracks()[0];
        let curve = doc.curve_track(track).unwrap().clone();
        let key_id = curve.dense_to_key()[0];
        let lane = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let clip_id = doc
            .add_clip(
                lane,
                Clip::new(
                    TickRange::try_new(Tick(80), Tick(80)).unwrap(),
                    Tick::ZERO,
                    FrameRate::FPS_24,
                    PayloadId(1),
                )
                .unwrap(),
            )
            .unwrap();
        let cues = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        let marker_id = doc
            .add_marker(
                cues,
                Marker::new(
                    TickRange::try_new(Tick(140), Tick(20)).unwrap(),
                    PayloadId(2),
                    "Cue".into(),
                ),
            )
            .unwrap();
        for _ in 1..10_000 {
            doc.add_track(None, TrackKind::Curve(curve.clone()))
                .unwrap();
        }
        scene.update();
        assert_eq!(scene.snapshot.curve_count(), 10_000);
        let points = [
            (
                (80., 40.),
                HoverTarget::Key {
                    track_id: track,
                    key_id,
                },
            ),
            (
                (120., 64.),
                HoverTarget::ClipBody {
                    track_id: lane,
                    clip_id,
                },
            ),
            (
                (140., 88.),
                HoverTarget::MarkerEdge {
                    track_id: cues,
                    marker_id,
                    is_end: false,
                },
            ),
        ];
        let mut hover = Self {
            scene,
            points,
            next: 0,
        };
        for (_, target) in points {
            assert!(hover.advance().hover);
            assert_eq!(hover.scene.snapshot.interaction.hovered, Some(target));
        }
        hover
    }

    pub fn advance(&mut self) -> UpdatedLayers {
        let pointer_px = self.points[self.next].0;
        self.next = (self.next + 1) % self.points.len();
        self.scene
            .view
            .handle_input(
                &mut self.scene.doc,
                TimelineInput::PointerMove {
                    pointer_px,
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        self.scene.update()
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
    fn variable_row_height_rebuild_and_scroll_zero_alloc() {
        use dopesheet::view::{RowHeightPolicy, RowLayoutConfig, TrackKindHeights};

        let mut doc = TimelineDoc::new(DocId(55));
        for _ in 0..2048 {
            let group = doc.add_track(None, TrackKind::Group).unwrap();
            doc.add_track(Some(group), TrackKind::Curve(CurveTrack::default()))
                .unwrap();
        }
        let topology = TopologyIndex::build(&doc);
        let mut filter = FilterWorkspace::default();
        let mut rows = ExpandedRowIndex::default();
        let layout = RowLayoutConfig {
            height_policy: RowHeightPolicy::ByKind(TrackKindHeights {
                group: 20.,
                curve: 30.,
                ..TrackKindHeights::uniform(24.)
            }),
            ..Default::default()
        };
        let overlay = ViewOverlayInput {
            row_height_overrides: &[(doc.root_tracks()[0], 40.)],
            ..Default::default()
        };
        let mut rebuild_and_scroll = || {
            filter.rebuild_with_layout(&doc, &topology, &overlay, &[], &layout, &mut rows);
            let count = rows.rows().len();
            assert_eq!(count, 4096);
            // The first group adds 20 pixels to all later prefix offsets.
            for (scroll, first, end) in [
                (0., 0, 20),
                (40., 1, 21),
                (50_020., 2000, 2020),
                (101_920., 4076, 4096),
            ] {
                let axis = rows
                    .row_axis(28., 528., scroll, layout.row_height_px)
                    .unwrap();
                assert_eq!(rows.visible_window_for_axis(axis), first..end);
                assert_eq!(axis.row_at_canvas_y(28., count), Some(first));
                assert_eq!(axis.row_at_canvas_y(527., count), Some(end - 1));
                assert_eq!(axis.row_at_canvas_y(528., count), None);
            }
        };
        rebuild_and_scroll();
        assert_zero(
            "variable row rebuild + scroll + hit test",
            rebuild_and_scroll,
        );
    }

    #[test]
    fn value_axis_ticks_and_text_pool_zero_alloc() {
        use dopesheet::model::{Marker, MarkerTrack};
        use dopesheet::view::SnapshotTextPool;

        let mut scene = Projection::warm(Trigger::Scroll);
        let markers = scene
            .doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        scene
            .doc
            .add_marker(
                markers,
                Marker::new(
                    TickRange::try_new(Tick(120), Tick::ZERO).unwrap(),
                    PayloadId(1),
                    "Cue α".into(),
                ),
            )
            .unwrap();
        scene.update();
        let axis = scene.snapshot.value_axis(&scene.view.viewport).unwrap();
        let mut ticks = Vec::new();
        let mut pool = SnapshotTextPool::default();
        let mut pack = || {
            axis.solve_ticks(36., &mut ticks);
            assert!(ticks.iter().any(|tick| tick.is_zero));
            assert!(axis.ticks_iter(36.).eq(ticks.iter().copied()));
            pool.pack_layers(&scene.doc, &scene.snapshot, UpdatedLayers::ALL);
            assert_eq!(pool.marker_label(0), Some("Cue α"));
            assert!(pool.row_name(0).is_some());
        };
        pack();
        assert_zero("value ticks + packed labels", pack);
    }

    #[test]
    fn curve_primitive_ranges_zero_alloc() {
        use dopesheet::curve::{CurveModifier, Interpolation, TangentMode};
        use dopesheet::view::VisibleCurveSegment;

        const WIDTH: f32 = 128.0;
        const TICKS: i64 = 1024;
        let mut doc = TimelineDoc::new(DocId(56));
        let mut selection = Vec::new();
        let tracks = [
            // value, authored spans, modified, expected segments/polyline/M4 strips/points/keys/envelopes
            (-2.0, 4, false, [4, 0, 0, 0, 5, 0]),
            (-1.0, 8, true, [1, 257, 0, 0, 9, 0]),
            (0.0, 512, false, [0, 0, 1, 257, 0, 0]),
            (1.0, 16, true, [1, 257, 0, 0, 17, 0]),
            (2.0, 1024, false, [0, 0, 1, 257, 0, 0]),
        ]
        .map(|(value, spans, modified, expected)| {
            let mut curve = CurveTrack::default();
            let tangent = KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Free,
                ..KeyTangent::default()
            };
            for i in 0..=spans {
                curve
                    .insert_key(CurveKey::new(Tick(i * TICKS / spans), value, tangent))
                    .unwrap();
            }
            if modified {
                curve
                    .set_modifiers(vec![CurveModifier::Stepped {
                        step_ticks: Tick(2),
                        offset_ticks: Tick::ZERO,
                        range: None,
                    }])
                    .unwrap();
            }
            let key = curve.dense_to_key()[spans as usize / 2];
            let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
            selection.push((track, key));
            (track, value, key, expected)
        });
        let mut snapshot = TimelineViewSnapshot::default();
        for mode in [
            ViewMode::Split {
                split_ratio: 0.5,
                y_mode: YAxisMode::Raw,
            },
            ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
        ] {
            let mut view = TimelineSession::new(
                SessionId(1),
                Viewport2D {
                    mode,
                    time_spanned: TICKS as f64,
                    canvas_px: (WIDTH, 600.),
                    value_min: -3.,
                    value_max: 3.,
                    ..Default::default()
                },
            );
            view.selection.keys.clone_from(&selection);
            update_view_snapshot(&mut doc, &view, &mut snapshot).unwrap();
            let axis = snapshot.value_axis(&view.viewport).unwrap();
            assert_eq!(snapshot.curve_count(), tracks.len());
            assert_zero("indexed curve slices", || {
                let mut ends = [0; 6];
                let interaction = &snapshot.interaction;
                assert_eq!(interaction.dense_graph_keys.len(), 2);
                assert_eq!(interaction.selected_dense_graph_keys, [0, 1]);
                assert!((0..2).all(|i| interaction.is_dense_graph_key_selected(i)));
                assert_eq!(interaction.tangent_handles.len(), 2 * tracks.len());
                for (i, (track, value, selected, counts)) in tracks.into_iter().enumerate() {
                    let entry = snapshot.curve_ranges(i).unwrap();
                    assert_eq!(entry.track_id, track);
                    assert_eq!(snapshot.curve_ranges_for_track(track), Some(entry));
                    let bounds = [
                        &entry.curve_segments,
                        &entry.polyline_points,
                        &entry.m4_strips,
                        &entry.m4_points,
                        &entry.graph_keys,
                        &entry.m4_spans,
                    ];
                    for ((end, range), count) in ends.iter_mut().zip(bounds).zip(counts) {
                        assert_eq!(*range, *end..*end + count, "track {track:?}");
                        *end += count;
                    }
                    let y = axis.value_to_y_f32(value);
                    for segment in snapshot.curve_segments_for(i) {
                        match *segment {
                            VisibleCurveSegment::CubicBezier {
                                track_id, p0, p3, ..
                            } => {
                                assert_eq!(track_id, track);
                                assert_eq!([p0[1].to_bits(), p3[1].to_bits()], [y.to_bits(); 2]);
                            }
                            VisibleCurveSegment::Polyline {
                                track_id,
                                point_start,
                                point_len,
                                ..
                            } => {
                                assert_eq!(track_id, track);
                                assert_eq!(
                                    point_start..point_start + point_len,
                                    entry.polyline_points
                                );
                            }
                            _ => panic!("unexpected segment for {track:?}: {segment:?}"),
                        }
                    }
                    for strip in snapshot.m4_strips_for(i) {
                        assert_eq!(strip.track_id, track);
                        assert_eq!(
                            strip.point_start..strip.point_start + strip.point_len,
                            entry.m4_points
                        );
                    }
                    for points in [
                        &snapshot.polyline_points[entry.polyline_points.clone()],
                        &snapshot.m4_points[entry.m4_points.clone()],
                    ] {
                        assert!(points.iter().all(|point| point[1].to_bits() == y.to_bits()));
                    }
                    let curve = doc.curve_track(track).unwrap();
                    let dense = interaction
                        .dense_graph_keys
                        .iter()
                        .filter(|key| key.track_id == track);
                    assert_eq!(dense.clone().count(), usize::from(counts[2] > 0));
                    for key in snapshot.graph_keys_for(i).iter().chain(dense) {
                        assert_eq!(key.track_id, track);
                        assert_eq!(curve.key(key.key_id).unwrap().tick, key.tick);
                        assert_eq!(key.value.to_bits(), value.to_bits());
                        if counts[2] > 0 {
                            assert_eq!(key.key_id, selected);
                        }
                    }
                    let handles = interaction
                        .tangent_handles
                        .iter()
                        .filter(|h| h.track_id == track);
                    assert_eq!(handles.clone().count(), 2);
                    for handle in handles {
                        assert!(handle.selected() && !handle.hovered());
                        assert_eq!((handle.track_id, handle.key_id), (track, selected));
                        assert_eq!(handle.knot_px[1].to_bits(), y.to_bits());
                    }
                }
                assert_eq!(
                    ends,
                    [
                        snapshot.curve_segments.len(),
                        snapshot.polyline_points.len(),
                        snapshot.m4_strips.len(),
                        snapshot.m4_points.len(),
                        snapshot.graph_keys.len(),
                        snapshot.m4_spans.len(),
                    ]
                );
            });
        }
    }

    #[test]
    fn multi_track_live_drag_zero_alloc() {
        use dopesheet::curve::QuatInterp;
        use dopesheet::eval::{evaluate_quat_at_view, sample_events_interval_view};
        use dopesheet::model::preview::KeyCollisionPolicy;
        use dopesheet::model::{Marker, MarkerTrack};

        let mut doc = TimelineDoc::new(DocId(57));
        let curve = build_dense_curve_track(3, 2, Extrapolation::Hold);
        let curve_key = curve.dense_to_key()[1];
        let scalar = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let quat = crate::build_quat_track(3, 2, QuatInterp::Slerp);
        let quat_key = quat.dense_to_key()[1];
        let expected = quat.quats()[1];
        let rotation = doc.add_track(None, TrackKind::Quat(quat)).unwrap();
        let mut events = DiscreteTrack::default();
        let event = events.insert_key(Tick(SEC), PayloadId(7)).unwrap();
        let discrete = doc.add_track(None, TrackKind::Discrete(events)).unwrap();
        let markers = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        let marker = doc
            .add_marker(
                markers,
                Marker::new(
                    TickRange::try_new(Tick(SEC), Tick(10)).unwrap(),
                    PayloadId(8),
                    "Cue".into(),
                ),
            )
            .unwrap();
        let lease = doc
            .begin_multi_key_lease(
                SessionId(1),
                &[(scalar, vec![curve_key])],
                &[(rotation, vec![quat_key])],
                &[(discrete, vec![event])],
                KeyCollisionPolicy::Reject,
                LocalEditIntent::default(),
            )
            .unwrap();
        let live = ReadView::Preview(lease);
        let mut hits = Vec::new();
        let mut drag = |offset| {
            let tick = Tick(SEC + offset);
            doc.update_multi_key_lease(
                lease,
                |_, key| Ok(CurveKey { tick, ..key.begin }),
                |_, _, _| Ok(tick),
            )
            .unwrap();
            assert_eq!(
                doc.resolve_quat_track(rotation, live).unwrap().times()[1],
                tick
            );
            assert_eq!(
                doc.resolve_curve_track(scalar, live)
                    .unwrap()
                    .samples()
                    .times()[1],
                tick
            );
            let q = evaluate_quat_at_view(&doc, rotation, tick.into(), live, None).unwrap();
            assert!(
                q.into_iter()
                    .zip(expected)
                    .all(|(a, b)| (a - b).abs() < 1e-12)
            );
            sample_events_interval_view(
                &doc,
                discrete,
                NestedScene::interval(),
                live,
                None,
                &mut hits,
            )
            .unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].timeline_time, tick.into());
        };
        drag(1);
        assert_zero("mixed key drag + live quaternion and event reads", || {
            for offset in 2..=60 {
                drag(offset);
            }
        });
        doc.cancel_lease(lease).unwrap();

        // Each document owns one active lease. Measure the marker phase separately.
        let lease = doc
            .begin_marker_lease(SessionId(1), &[(markers, vec![marker])])
            .unwrap();
        let mut move_marker = |offset| {
            let range = TickRange::try_new(Tick(SEC + offset), Tick(10)).unwrap();
            doc.update_marker_lease(lease, |_, _, _| Ok(range)).unwrap();
            assert_eq!(
                doc.resolve_marker(marker, ReadView::Preview(lease))
                    .unwrap()
                    .range,
                range
            );
        };
        move_marker(1);
        assert_zero("marker drag + live read", || {
            for offset in 2..=60 {
                move_marker(offset);
            }
        });
        doc.cancel_lease(lease).unwrap();
    }

    #[test]
    fn coalesced_history_bounded_memory() {
        use dopesheet::{CoalesceKey, DopesheetWorkspace, KeyFieldEdit};
        let mut doc = TimelineDoc::new(DocId(58));
        let mut curve = CurveTrack::default();
        let original = CurveKey::new(Tick(80), 0., KeyTangent::default());
        let key = curve.insert_key(original).unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let mut workspace = DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();
        let edit = |workspace: &mut DopesheetWorkspace, i| {
            workspace
                .apply_key_field_edit(
                    track,
                    key,
                    KeyFieldEdit::Value(f64::from(i)),
                    Some(CoalesceKey::new(1)),
                )
                .unwrap()
                .unwrap();
            assert_eq!(workspace.history().undo_len(), 1);
            assert_eq!(
                workspace.doc().curve_track(track).unwrap().values(),
                &[f64::from(i)]
            );
        };
        edit(&mut workspace, 1);
        let bytes = workspace.history().total_bytes();
        assert!(bytes <= 4096, "coalesced history retained {bytes} B");
        // Warm history and the bounded publication log before measuring retained growth.
        for i in 2..=200 {
            edit(&mut workspace, i);
            assert_eq!(workspace.history().total_bytes(), bytes);
        }
        let stats = allocation_counter::measure(|| {
            for i in 201..=400 {
                edit(&mut workspace, i);
                assert_eq!(workspace.history().total_bytes(), bytes);
            }
        });
        assert_eq!(stats.bytes_current, 0, "coalesced history grew: {stats:?}");
        assert!(stats.bytes_max <= 4096, "coalesced history peak: {stats:?}");
        assert!(
            stats.bytes_total <= 200 * 4096,
            "coalesced edits exceeded allocation budget: {stats:?}"
        );
        println!(
            "coalesced history: {bytes} B retained, {} B peak across 200 edits",
            stats.bytes_max
        );
        workspace.undo().unwrap().unwrap();
        assert_eq!(workspace.history().undo_len(), 0);
        assert_eq!(
            workspace.doc().curve_track(track).unwrap().key(key),
            Some(original)
        );
    }

    #[test]
    fn hover_10k_curves_isolated() {
        let mut hover = HoverScene::warm();
        let before = hover.scene.snapshot.layer_revisions;
        assert_zero("10k curves key/clip/marker hover", || {
            for _ in 0..8 {
                for (_, target) in hover.points {
                    let layers = hover.advance();
                    assert!(layers.hover && !layers.geometry && !layers.curves && !layers.rows);
                    let snapshot = &hover.scene.snapshot;
                    assert_eq!(snapshot.interaction.hovered, Some(target));
                    let hi = snapshot.interaction.hovered_indices;
                    match target {
                        HoverTarget::Key { .. } => assert!(hi.dopesheet_key.is_some()),
                        HoverTarget::ClipBody { .. }
                        | HoverTarget::ClipEdge { .. }
                        | HoverTarget::ClipFadeHandle { .. }
                        | HoverTarget::ClipWarpKey { .. } => {
                            assert!(hi.clip.is_some());
                        }
                        HoverTarget::LoopRangeEdge { .. } | HoverTarget::LoopRangeBody => {}
                        HoverTarget::Marker { .. } | HoverTarget::MarkerEdge { .. } => {
                            assert!(hi.marker.is_some());
                        }
                        HoverTarget::Row { .. } => assert!(hi.row.is_some()),
                        HoverTarget::TangentHandle { .. } => assert!(hi.tangent_handle.is_some()),
                    }
                    assert_eq!(
                        snapshot.layer_revisions.static_content,
                        before.static_content
                    );
                    assert_eq!(snapshot.layer_revisions.storage, before.storage);
                }
            }
        });
    }

    #[test]
    fn m4_envelope_100k_zero_alloc() {
        let mut scene = RawGraph::mocap(DenseCurveOutput::Envelope);
        assert_zero("100k M4 envelope", || {
            let snapshot = scene.rebuild();
            assert!(snapshot.m4_points.is_empty() && snapshot.m4_strips.is_empty());
            assert_ne!(snapshot.m4_spans.len(), 0);
            assert_eq!(snapshot.m4_spans_for(0), snapshot.m4_spans);
        });
    }

    #[test]
    fn external_undo_incremental_budget() {
        use dopesheet::interaction::{QuantizeGrid, SelectionIntent, plan_quantize_keys};
        use dopesheet::model::preview::KeyCollisionPolicy;
        use dopesheet::{
            CommitKind, HistoryPolicy, LinkGroupId, MultiViewHost, PaneLinkPolicy,
            PendingPaneChanges, TimelineUndoRecord,
        };

        let mut doc = TimelineDoc::new(DocId(61));
        let mut curve = CurveTrack::default();
        let [source, target, _] = [90, 100, 120].map(|t| {
            curve
                .insert_key(CurveKey::new(Tick(t), t as f64, KeyTangent::default()))
                .unwrap()
        });
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let mut host = MultiViewHost::from_doc(doc).unwrap();
        host.set_history_policy(HistoryPolicy::External);
        let panes: [SessionId; 2] = core::array::from_fn(|_| {
            let id = host
                .create_pane(Viewport2D {
                    time_spanned: 400.,
                    canvas_px: (400., 240.),
                    ..Default::default()
                })
                .unwrap();
            host.set_pane_link(
                id,
                Some(LinkGroupId::from_raw(1, 1)),
                PaneLinkPolicy::SELECTION,
            )
            .unwrap();
            host.pane_mut(id)
                .unwrap()
                .session_mut()
                .selection
                .keys
                .push((track, source));
            host.update_snapshot(id).unwrap();
            id
        });
        let stats = allocation_counter::measure(|| {
            let delta = plan_quantize_keys(
                host.doc(),
                &host.pane(panes[0]).unwrap().session().selection,
                QuantizeGrid::TickStep(Tick(100)),
                KeyCollisionPolicy::KeepExisting,
            )
            .unwrap()
            .into_inner()
            .unwrap();
            let mut inverse: Option<TimelineUndoRecord> = None;
            for kind in [CommitKind::Edited, CommitKind::Undo, CommitKind::Redo] {
                let tx = if let Some(record) = inverse.take() {
                    host.replay_undo(record).unwrap()
                } else {
                    host.apply_external_delta(Some(panes[0]), &delta, kind, "Quantize")
                        .unwrap()
                        .unwrap()
                };
                assert_eq!(tx.summary.kind, kind);
                if kind != CommitKind::Undo {
                    assert_eq!(
                        tx.receipt.selection.replaced_keys,
                        [(track, source, target)]
                    );
                }
                inverse = tx.undo;
                assert_eq!(inverse.as_ref().unwrap().expected_stamp(), host.stamp());
                for pane in panes {
                    let PendingPaneChanges::Incremental(changes) = host.pending_changes(pane)
                    else {
                        panic!("missing incremental publication for {kind:?}");
                    };
                    assert_eq!(changes.len(), 1);
                    assert_eq!(changes[0].selection, tx.receipt.selection);
                    let update = host.update_snapshot_detailed(pane).unwrap();
                    assert!(!update.full_rebuild);
                    assert_eq!(
                        update.snapshot.dopesheet_keys.len(),
                        if kind == CommitKind::Undo { 3 } else { 2 }
                    );
                    assert_eq!(host.pending_changes(pane), PendingPaneChanges::UpToDate);
                    assert_eq!(
                        host.pane(pane).unwrap().session().selection.keys,
                        [(track, target)]
                    );
                    // Select the restored source so redo must remap it again.
                    if kind == CommitKind::Undo {
                        host.pane_mut(pane)
                            .unwrap()
                            .session_mut()
                            .selection
                            .select_key(track, source, SelectionIntent::Replace);
                    }
                }
            }
        });
        println!(
            "external apply + undo + redo, two linked panes: {} B",
            stats.bytes_total
        );
        assert!(stats.bytes_total < 64 * 1024, "{stats:?}");
    }

    #[test]
    fn wasm_schema_4_hover_and_partial_edit() {
        let mut doc = TimelineDoc::new(DocId(62));
        for _ in 0..3 {
            let curve = build_dense_curve_track(3, 10, Extrapolation::Hold);
            doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        }
        let bytes = dopesheet::binary::encode_doc(&doc).unwrap();
        let mut studio = dopesheet_wasm::WasmStudio::new_studio_demo(1200., 400.);
        assert_eq!(studio.schema_version(), 4);
        studio.load_dsbin(&bytes, bytes.len() as f64).unwrap();
        studio.set_view_mode(2.).unwrap();
        studio.update_snapshot().unwrap();
        // Each track's middle key is centered after frame_all. Demo rows are 32 px high.
        let y = studio.ruler_height_px() + 48.;
        for x in [600., 640.] {
            studio.pointer_move(x, y, false, false, false).unwrap();
            studio.update_snapshot().unwrap();
        }
        let buffer_sizes = |s: &dopesheet_wasm::WasmStudio| {
            [
                (3, s.keys_xy_len()),
                (4, s.key_ids_len()),
                (9, s.curve_lines_len()),
                (10, s.curve_data_len()),
                (14, s.graph_keys_len()),
                (15, s.graph_key_ids_len()),
            ]
        };
        let before = buffer_sizes(&studio);
        let storage = studio.storage_revision();
        let content = studio.static_content_revision();
        assert_zero("Schema 4 hover + packing", || {
            for x in [600., 640., 600.] {
                let hover = studio.hover_revision();
                studio.pointer_move(x, y, false, false, false).unwrap();
                studio.update_snapshot().unwrap();
                assert!(studio.hover_revision() > hover);
                assert_eq!(studio.static_content_revision(), content);
                assert_eq!(studio.storage_revision(), storage);
                assert_eq!(studio.dirty_layers_mask(), (1 << 7) | (1 << 8));
                // Only tangent controls, dense controls, hover target, and hover time can change.
                let (patches, tail) = studio.dirty_ranges().as_chunks::<4>();
                assert_eq!(tail, [] as [u32; 0]);
                assert!(patches.iter().any(|p| p[0] == 50));
                assert!(studio.hover_target_len() == 0 || studio.hover_target_len() == 13);
                assert!(
                    patches
                        .iter()
                        .all(|p| matches!(p[0], 16 | 17 | 48..=50 | 53 | 64 | 65))
                );
            }
        });
        assert!(
            studio
                .pointer_down(600., y, 0., false, false, false)
                .unwrap()
        );
        studio.pointer_move(640., y, false, false, false).unwrap();
        assert!(studio.pointer_up(640., y, 0., false, false, false).unwrap());
        studio.update_snapshot().unwrap();
        assert_eq!(studio.storage_revision(), storage);
        assert!(studio.static_content_revision() > content);
        // Three equal-sized tracks. The middle third must be patched in element units.
        let (patches, tail) = studio.dirty_ranges().as_chunks::<4>();
        assert_eq!(tail, [] as [u32; 0]);
        assert!(patches.iter().all(|p| p[0] != 51));
        assert_eq!(buffer_sizes(&studio), before);
        for (id, total) in before {
            let total = u32::try_from(total).unwrap();
            assert!(total > 0 && total.is_multiple_of(3));
            let mut records = patches.iter().filter(|p| p[0] == id);
            assert_eq!(
                records.next(),
                Some(&[id, total / 3, total / 3, total]),
                "{patches:?}"
            );
            assert!(records.next().is_none());
        }
        assert!(studio.undo().unwrap());
    }

    #[test]
    fn incremental_projection_budget() {
        for (trigger, name) in TRIGGERS {
            let mut scene = Projection::warm(trigger);
            let expected = UpdatedLayers {
                overlay: matches!(trigger, Trigger::Scroll | Trigger::Marquee),
                hover: matches!(trigger, Trigger::Hover),
                controls: matches!(trigger, Trigger::Hover),
                geometry: matches!(trigger, Trigger::Scroll),
                rows: matches!(trigger, Trigger::Scroll),
                ..Default::default()
            };
            for _ in 0..2 {
                let before = scene.snapshot.layer_revisions;
                assert_zero(name, || {
                    scene.advance(trigger);
                    assert_eq!(scene.update(), expected, "{name}");
                });
                if matches!(trigger, Trigger::Hover) {
                    assert_eq!(
                        scene.snapshot.layer_revisions.static_content,
                        before.static_content
                    );
                    assert_eq!(scene.snapshot.layer_revisions.storage, before.storage);
                }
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
        let plan = CompiledCurvePlan::compile_with_policy(
            &doc,
            &requests,
            base.len(),
            EvalPolicy::playback(),
        )
        .unwrap();
        let mut batch = CompiledCurveBatch::new();
        batch
            .compile_with_policy(&doc, &requests, base.len(), EvalPolicy::playback())
            .unwrap();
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

    #[test]
    fn hover_time_same_target_10k_zero_alloc() {
        let mut hover = HoverScene::warm();
        let row_y = hover.points[2].0.1;
        // Warm hover on empty part of marker row.
        hover
            .scene
            .view
            .handle_input(
                &mut hover.scene.doc,
                TimelineInput::PointerMove {
                    pointer_px: (300.0, row_y),
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        update_view_snapshot(
            &mut hover.scene.doc,
            &hover.scene.view,
            &mut hover.scene.snapshot,
        )
        .unwrap();
        assert!(matches!(
            hover.scene.snapshot.interaction.hovered,
            Some(HoverTarget::Row { .. })
        ));
        let before = hover.scene.snapshot.layer_revisions;
        assert_zero("10k curves same-row hover_time", || {
            for step in 0..100 {
                let x = 301.0 + step as f32;
                hover
                    .scene
                    .view
                    .handle_input(
                        &mut hover.scene.doc,
                        TimelineInput::PointerMove {
                            pointer_px: (x, row_y),
                            modifiers: Modifiers::default(),
                        },
                    )
                    .unwrap();
                let layers = update_view_snapshot(
                    &mut hover.scene.doc,
                    &hover.scene.view,
                    &mut hover.scene.snapshot,
                )
                .unwrap();
                assert_eq!(
                    layers,
                    UpdatedLayers {
                        hover: true,
                        ..Default::default()
                    }
                );
                assert_eq!(
                    hover.scene.snapshot.layer_revisions.static_content,
                    before.static_content
                );
                assert_eq!(hover.scene.snapshot.layer_revisions.storage, before.storage);
                assert_eq!(
                    hover.scene.snapshot.layer_revisions.controls,
                    before.controls
                );
            }
        });
    }

    #[test]
    fn live_drag_overlay_100k_zero_alloc() {
        use dopesheet::TickReal;
        use dopesheet::curve::Interpolation;
        let mut doc = TimelineDoc::new(DocId(77));
        let mut curve = CurveTrack::default();
        let mut target_key = None;
        for i in 0..100_000_i64 {
            let id = curve
                .insert_key(CurveKey::new(
                    Tick(i * 10),
                    (i % 7) as f64 * 0.25,
                    KeyTangent {
                        interpolation: Interpolation::Linear,
                        ..KeyTangent::default()
                    },
                ))
                .unwrap();
            if i == 50 {
                target_key = Some(id);
            }
        }
        let _track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let mut viewport = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 1000.0,
            value_min: -1.0,
            value_max: 2.0,
            canvas_px: (1000.0, 400.0),
            mode: ViewMode::Split {
                split_ratio: 0.5,
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        };
        viewport.layout.ruler_height_px = 28.0;
        let mut session = TimelineSession::new(SessionId(77), viewport);
        session.profile.drag_threshold_px = 0.0;
        session.snap_config.enabled_time = true;
        session.snap_config.enabled_value = true;
        session.snap_config.value_step = 0.5;
        let mut snapshot = TimelineViewSnapshot::default();
        update_view_snapshot(&mut doc, &session, &mut snapshot).unwrap();

        let key_px = snapshot
            .graph_keys
            .iter()
            .find(|k| k.key_id == target_key.unwrap())
            .unwrap()
            .position_px;
        session
            .handle_input(
                &mut doc,
                TimelineInput::PointerDown {
                    button: PointerButton::Primary,
                    pointer_px: (key_px[0], key_px[1]),
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        // Warm first live move + snapshot overlay capacity across snap release radius.
        for &(dx, dy) in &[(15.0_f32, -10.0_f32), (45.0, -35.0), (15.0, -10.0)] {
            session
                .handle_input(
                    &mut doc,
                    TimelineInput::PointerMove {
                        pointer_px: (key_px[0] + dx, key_px[1] + dy),
                        modifiers: Modifiers::default(),
                    },
                )
                .unwrap();
            update_view_snapshot(&mut doc, &session, &mut snapshot).unwrap();
        }
        assert_eq!(snapshot.ghost_keys.len(), 1);
        assert!(session.active_drag_feedback().is_some());

        assert_zero("100k live drag + ghost + HUD + snap", || {
            for step in 0..16 {
                let (dx, dy) = if step % 2 == 0 {
                    (45.0_f32, -35.0_f32)
                } else {
                    (15.0_f32, -10.0_f32)
                };
                let seq_before = doc.preview_seq();
                session
                    .handle_input(
                        &mut doc,
                        TimelineInput::PointerMove {
                            pointer_px: (key_px[0] + dx, key_px[1] + dy),
                            modifiers: Modifiers::default(),
                        },
                    )
                    .unwrap();
                assert!(doc.preview_seq() > seq_before);
                assert!(session.active_drag_feedback().is_some());
                let layers = update_view_snapshot(&mut doc, &session, &mut snapshot).unwrap();
                assert!(layers.curves);
                assert_eq!(snapshot.ghost_keys.len(), 1);
            }
        });
    }
}
