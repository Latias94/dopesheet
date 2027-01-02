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
                        HoverTarget::LoopRangeEdge { .. }
                        | HoverTarget::LoopRangeBody
                        | HoverTarget::WorkRangeEdge { .. }
                        | HoverTarget::WorkRangeBody => {}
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
    fn wasm_schema_6_hover_and_partial_edit() {
        let mut doc = TimelineDoc::new(DocId(62));
        for _ in 0..3 {
            let curve = build_dense_curve_track(3, 10, Extrapolation::Hold);
            doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        }
        let bytes = dopesheet::binary::encode_doc(&doc).unwrap();
        let mut studio = dopesheet_wasm::WasmStudio::new_studio_demo(1200., 400.);
        assert_eq!(studio.schema_version(), 6);
        assert_eq!(studio.buffer_count(), 91);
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
        assert_zero("Schema 6 hover + packing", || {
            for x in [600., 640., 600.] {
                let hover = studio.hover_revision();
                studio.pointer_move(x, y, false, false, false).unwrap();
                studio.update_snapshot().unwrap();
                assert!(studio.hover_revision() > hover);
                assert_eq!(studio.static_content_revision(), content);
                assert_eq!(studio.storage_revision(), storage);
                assert_eq!(studio.dirty_layers_mask(), (1 << 7) | (1 << 8));
                // Only tangent controls, dense controls, hover target, hover time, and razor guide can change.
                let (patches, tail) = studio.dirty_ranges().as_chunks::<4>();
                assert_eq!(tail, [] as [u32; 0]);
                assert!(patches.iter().any(|p| p[0] == 50));
                assert!(studio.hover_target_len() == 0 || studio.hover_target_len() == 13);
                assert!(
                    patches
                        .iter()
                        .all(|p| matches!(p[0], 16 | 17 | 48..=50 | 53 | 64 | 65 | 72 | 73))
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

    #[test]
    fn v08_color_rgba_strip_and_channel_drag_zero_alloc() {
        use dopesheet::curve::Interpolation;
        use dopesheet::model::ChannelGroup;
        use dopesheet::view::update_view_snapshot_detailed;

        let linear = KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        };
        let mut doc = TimelineDoc::new(DocId(801));
        let group = doc.add_track(None, TrackKind::Group).unwrap();
        let mut make_ch = |v0: f64, v1: f64| {
            let mut c = CurveTrack::default();
            let k0 = c.insert_key(CurveKey::new(Tick::ZERO, v0, linear)).unwrap();
            let k1 = c
                .insert_key(CurveKey::new(Tick(2 * SEC), v1, linear))
                .unwrap();
            let id = doc.add_track(Some(group), TrackKind::Curve(c)).unwrap();
            (id, k0, k1)
        };
        let (r, _, r_k1) = make_ch(0.0, 0.25);
        let (g, _, _) = make_ch(0.2, 0.8);
        let (b, _, _) = make_ch(0.5, 0.5);
        let (a, _, _) = make_ch(1.0, 1.0);
        let cg = doc
            .add_channel_group(ChannelGroup::ColorRgba([r, g, b, a]))
            .unwrap();

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (4 * SEC) as f64,
            canvas_px: (600., 300.),
            ..Default::default()
        };
        let mut session = TimelineSession::new(SessionId(801), viewport);
        session.follow_active_preview = true;
        let mut snapshot = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
        assert_eq!(snapshot.row_color_ramp_strips(0).len(), 1);
        assert_eq!(snapshot.row_color_ramp_strips(0)[0].group_id, cg);

        let lease = doc
            .begin_local_lease(
                SessionId(801),
                &[(r, vec![r_k1])],
                LocalEditIntent::default(),
            )
            .unwrap();
        // Warm live preview + incremental strip projection once before measuring.
        for val in [0.5_f64, 1.0] {
            doc.update_local_lease(lease, |_, key| {
                Ok(CurveKey {
                    value: val,
                    ..key.begin
                })
            })
            .unwrap();
            update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
        }

        assert_zero(
            "v0.8 ColorRgba strip projection + live channel drag",
            || {
                for step in 0..16 {
                    let val = if step % 2 == 0 { 0.0 } else { 1.0 };
                    doc.update_local_lease(lease, |_, key| {
                        Ok(CurveKey {
                            value: val,
                            ..key.begin
                        })
                    })
                    .unwrap();
                    let update =
                        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
                    assert!(!update.full_rebuild);
                    let strip = snapshot.row_color_ramp_strips(0)[0];
                    let end = strip.stop_start as usize + strip.stop_len as usize;
                    let expected_r = if step % 2 == 0 { 0 } else { 255 };
                    assert_eq!(snapshot.color_ramp_stops[end - 1].rgba[0], expected_r);
                }
            },
        );
        doc.cancel_lease(lease).unwrap();
    }

    #[test]
    fn v08_discrete_bands_and_text_pool_zero_alloc() {
        use dopesheet::model::{DiscreteKind, PayloadMeta, PayloadMetaKey};

        let mut doc = TimelineDoc::new(DocId(802));
        let mut bool_track = DiscreteTrack::default();
        bool_track.set_kind(DiscreteKind::Bool);
        bool_track.insert_key(Tick(-SEC), PayloadId(0)).unwrap();
        bool_track.insert_key(Tick(SEC), PayloadId(1)).unwrap();
        doc.add_track(None, TrackKind::Discrete(bool_track))
            .unwrap();

        let mut enum_track = DiscreteTrack::default();
        enum_track.set_kind(DiscreteKind::Enum);
        enum_track.insert_key(Tick::ZERO, PayloadId(10)).unwrap();
        enum_track.insert_key(Tick(2 * SEC), PayloadId(20)).unwrap();
        let t_enum = doc
            .add_track(None, TrackKind::Discrete(enum_track))
            .unwrap();
        doc.upsert_payload_meta(
            PayloadMetaKey::Track(t_enum, PayloadId(10)),
            PayloadMeta {
                label: "Sprint".into(),
                color_token: 4,
            },
        )
        .unwrap();

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (4 * SEC) as f64,
            canvas_px: (800., 200.),
            ..Default::default()
        };
        let overlay = ViewOverlayInput::default();
        let mut snapshot = TimelineViewSnapshot::default();
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &viewport,
            &overlay,
            &mut snapshot,
        )
        .unwrap();

        assert_zero("v0.8 DiscreteTrack bands + sticky text pool", || {
            for _ in 0..8 {
                build_view_snapshot(
                    &mut doc,
                    ReadView::Committed,
                    &viewport,
                    &overlay,
                    &mut snapshot,
                )
                .unwrap();
                let b_spans = snapshot.row_discrete_spans(0);
                assert_eq!(b_spans.len(), 2);
                assert_eq!(
                    snapshot.text_pool.slice(b_spans[0].label_range.unwrap()),
                    Some("False")
                );
                assert_eq!(
                    snapshot.text_pool.slice(b_spans[1].label_range.unwrap()),
                    Some("True")
                );
                let e_spans = snapshot.row_discrete_spans(1);
                assert_eq!(e_spans.len(), 2);
                assert_eq!(
                    snapshot.text_pool.slice(e_spans[0].label_range.unwrap()),
                    Some("Sprint")
                );
                assert_eq!(
                    snapshot.text_pool.slice(e_spans[1].label_range.unwrap()),
                    Some("20")
                );
            }
        });
    }

    #[test]
    fn v08_quat_graph_modes_and_discontinuity_zero_alloc() {
        use core::f64::consts::FRAC_PI_4;
        use dopesheet::curve::QuatInterp;
        use dopesheet::model::QuatTrack;
        use dopesheet::view::{GraphSeriesKind, QuatDiscontinuityKind, QuatGraphMode};

        let mut doc = TimelineDoc::new(DocId(803));
        let mut q = QuatTrack::default();
        let q0 = [0.0, 0.0, 0.0, 1.0];
        let q1_neg = [0.0, 0.0, -FRAC_PI_4.sin(), -FRAC_PI_4.cos()];
        let q2_pos = [0.0, 0.0, (FRAC_PI_4 * 0.5).sin(), (FRAC_PI_4 * 0.5).cos()];
        q.insert_key(Tick::ZERO, q0, QuatInterp::Slerp).unwrap();
        q.insert_hermite_key(Tick(SEC), q1_neg, [0.0; 4], [0.0; 4])
            .unwrap();
        q.insert_key(Tick(2 * SEC), q2_pos, QuatInterp::Slerp)
            .unwrap();
        doc.add_track(None, TrackKind::Quat(q)).unwrap();

        let mut vp = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (2 * SEC) as f64,
            value_min: -1.5,
            value_max: 1.5,
            canvas_px: (600., 300.),
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            quat_graph_mode: QuatGraphMode::ComponentsXyzw,
            ..Default::default()
        };
        let overlay = ViewOverlayInput::default();
        let mut snapshot = TimelineViewSnapshot::default();
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snapshot).unwrap();

        assert_zero(
            "v0.8 QuatTrack ComponentsXyzw + ±q discontinuities",
            || {
                for _ in 0..8 {
                    build_view_snapshot(
                        &mut doc,
                        ReadView::Committed,
                        &vp,
                        &overlay,
                        &mut snapshot,
                    )
                    .unwrap();
                    assert_eq!(snapshot.curve_count(), 4);
                    assert_eq!(snapshot.quat_discontinuities.len(), 2);
                    assert_eq!(
                        snapshot.quat_discontinuities[0].kind,
                        QuatDiscontinuityKind::DoubleCoverAutoAligned
                    );
                    assert_eq!(
                        snapshot.quat_discontinuities[1].kind,
                        QuatDiscontinuityKind::DoubleCoverHermiteFlip
                    );
                }
            },
        );

        vp.quat_graph_mode = QuatGraphMode::AngularVelocityDeg;
        vp.value_min = 0.0;
        vp.value_max = 180.0;
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snapshot).unwrap();

        assert_zero("v0.8 QuatTrack AngularVelocityDeg projection", || {
            for _ in 0..8 {
                build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snapshot)
                    .unwrap();
                assert_eq!(snapshot.curve_count(), 1);
                assert_eq!(
                    snapshot.curve_ranges(0).unwrap().series_kind,
                    GraphSeriesKind::QuatAngularVelocity
                );
                assert!((snapshot.graph_keys[0].value - 90.0).abs() < 1e-6);
            }
        });
    }

    #[test]
    fn v08_ghost_curve_bank_toggle_zero_alloc() {
        use dopesheet::curve::Interpolation;
        use dopesheet::transaction::{EditDelta, EditOp, apply_delta};
        use dopesheet::view::{SegmentOriginFlags, update_view_snapshot_detailed};

        let linear = KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        };
        let mut doc = TimelineDoc::new(DocId(804));
        let mut curve = CurveTrack::default();
        curve
            .insert_key(CurveKey::new(Tick::ZERO, 0.0, linear))
            .unwrap();
        let k1 = curve
            .insert_key(CurveKey::new(Tick(2 * SEC), 10.0, linear))
            .unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (2 * SEC) as f64,
            canvas_px: (400., 228.),
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Normalized,
            },
            ..Default::default()
        };
        let mut session = TimelineSession::new(SessionId(804), viewport);
        assert_eq!(session.capture_ghost_curves(&doc, &[track]).unwrap(), 1);

        let delta = EditDelta::new(
            &doc,
            vec![EditOp::UpdateCurveKey {
                track,
                id: k1,
                key: CurveKey::new(Tick(2 * SEC), 20.0, linear),
            }],
        );
        apply_delta(&mut doc, &delta).unwrap();

        let mut snapshot = TimelineViewSnapshot::default();
        // Warm visible and hidden states once.
        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
        assert_eq!(snapshot.ghost_curve_segments.len(), 1);
        assert!(
            snapshot.ghost_curve_segments[0]
                .origin()
                .contains(SegmentOriginFlags::GHOST_REFERENCE)
        );
        session.toggle_ghost_curves();
        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
        session.toggle_ghost_curves();
        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();

        let static_before = snapshot.layer_revisions.static_content;
        let storage_before = snapshot.layer_revisions.storage;
        assert_zero("v0.8 GhostCurveBank overlay toggle", || {
            for step in 0..8 {
                let visible = session.toggle_ghost_curves();
                let overlay_before = snapshot.layer_revisions.overlay;
                let update =
                    update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
                assert!(update.layers.overlay);
                assert!(!update.layers.geometry && !update.layers.curves && !update.layers.rows);
                assert_eq!(snapshot.layer_revisions.static_content, static_before);
                assert_eq!(snapshot.layer_revisions.storage, storage_before);
                assert!(snapshot.layer_revisions.overlay > overlay_before);
                assert_eq!(snapshot.ghost_curve_segments.len(), usize::from(visible));
                assert_eq!(visible, step % 2 == 1);
            }
        });
    }

    #[test]
    fn v08_razor_hover_preview_zero_alloc() {
        use dopesheet::interaction::EditToolMode;
        use dopesheet::view::update_view_snapshot_detailed;

        let mut doc = TimelineDoc::new(DocId(805));
        let lane = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        doc.add_clip(
            lane,
            Clip::new(
                TickRange::try_new(Tick::ZERO, Tick(4 * SEC)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (4 * SEC) as f64,
            canvas_px: (800., 200.),
            ..Default::default()
        };
        let mut session = TimelineSession::new(SessionId(805), viewport);
        session.tool_mode = EditToolMode::Razor;
        let mut snapshot = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
        let row_y = snapshot.visible_rows[0].row_y_px + snapshot.visible_rows[0].height_px * 0.5;

        // Warm two Razor hover positions before measuring.
        for x in [200.0_f32, 360.0] {
            session
                .handle_input(
                    &mut doc,
                    TimelineInput::PointerMove {
                        pointer_px: (x, row_y),
                        modifiers: Modifiers::default(),
                    },
                )
                .unwrap();
            update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
        }
        assert!(snapshot.interaction.razor_guide.is_some());

        let static_before = snapshot.layer_revisions.static_content;
        let storage_before = snapshot.layer_revisions.storage;
        for step in 0..16 {
            let x = 220.0 + (step % 4) as f32 * 80.0;
            let inter_before = snapshot.layer_revisions.interaction;
            session
                .handle_input(
                    &mut doc,
                    TimelineInput::PointerMove {
                        pointer_px: (x, row_y),
                        modifiers: Modifiers::default(),
                    },
                )
                .unwrap();
            assert_zero("v0.8 Razor hover preview interaction-only", || {
                let update =
                    update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
                assert!(update.layers.hover);
                assert!(!update.layers.geometry && !update.layers.curves && !update.layers.rows);
                assert_eq!(snapshot.layer_revisions.static_content, static_before);
                assert_eq!(snapshot.layer_revisions.storage, storage_before);
                assert!(snapshot.layer_revisions.interaction > inter_before);
                assert!(snapshot.interaction.razor_guide.is_some());
            });
        }
    }

    #[test]
    fn v08_curve_isolation_toggle_styles_only_zero_alloc() {
        use dopesheet::view::{
            CurveIsolationMode, CurveVisualFlags, ProjectionDamage, update_view_snapshot_detailed,
        };

        let mut doc = TimelineDoc::new(DocId(806));
        let t0 = doc
            .add_track(
                None,
                TrackKind::Curve(build_dense_curve_track(16, 4, Extrapolation::Hold)),
            )
            .unwrap();
        let _t1 = doc
            .add_track(
                None,
                TrackKind::Curve(build_dense_curve_track(16, 4, Extrapolation::Hold)),
            )
            .unwrap();

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (4 * SEC) as f64,
            value_min: -2.,
            value_max: 2.,
            canvas_px: (600., 300.),
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Default::default()
        };
        let mut session = TimelineSession::new(SessionId(806), viewport);
        assert!(session.toggle_pin_curve(t0));
        let mut snapshot = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();

        // Warm Off <-> DimUnpinned once.
        session.set_curve_isolation(CurveIsolationMode::DimUnpinned);
        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
        session.set_curve_isolation(CurveIsolationMode::Off);
        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();

        let storage_before = snapshot.layer_revisions.storage;
        let segs_before = snapshot.curve_segments.len();
        assert_zero("v0.8 CurveIsolationMode Off <-> DimUnpinned", || {
            for step in 0..8 {
                let next = if step % 2 == 0 {
                    CurveIsolationMode::DimUnpinned
                } else {
                    CurveIsolationMode::Off
                };
                session.set_curve_isolation(next);
                let update =
                    update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
                assert!(!update.full_rebuild);
                assert_eq!(update.damage, &[ProjectionDamage::Styles]);
                assert_eq!(snapshot.layer_revisions.storage, storage_before);
                assert_eq!(snapshot.curve_segments.len(), segs_before);
                assert_eq!(
                    snapshot
                        .curve_flags(1)
                        .contains(CurveVisualFlags::ISOLATION_DIMMED),
                    next == CurveIsolationMode::DimUnpinned
                );
            }
        });
    }

    #[test]
    fn v08_key_metadata_no_envelope_invalidation_zero_alloc() {
        use dopesheet::curve::{Interpolation, TangentMode};
        use dopesheet::model::KeyframeType;
        use dopesheet::transaction::{
            EditDelta, EditOp, EditOutcome, TrackChangeMask, apply_delta,
        };
        use dopesheet::view::{
            ProjectionDamage, update_view_snapshot_detailed, update_view_snapshot_with_changes,
        };

        let cubic = KeyTangent {
            in_dt: -1e8,
            in_dv: -0.5,
            out_dt: 1e8,
            out_dv: 0.5,
            interpolation: Interpolation::CubicBezier,
            tangent_mode: TangentMode::Free,
            ..KeyTangent::default()
        };
        let mut doc = TimelineDoc::new(DocId(807));
        let mut curve = CurveTrack::default();
        let k0 = curve
            .insert_key(CurveKey::new(Tick::ZERO, 0.0, cubic))
            .unwrap();
        curve
            .insert_key(CurveKey::new(Tick(2 * SEC), 1.0, cubic))
            .unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        // Populate CurveEnvelopeTree and verify cached root is present.
        doc.query_curve_range_bounds(
            track,
            ReadView::Committed,
            Tick::ZERO.into(),
            Tick(2 * SEC).into(),
        )
        .unwrap()
        .unwrap();
        assert!(
            doc.curve_track(track)
                .unwrap()
                .envelope()
                .cached_full_bounds(1)
                .is_some()
        );

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (2 * SEC) as f64,
            value_min: -1.0,
            value_max: 2.0,
            canvas_px: (600., 300.),
            mode: ViewMode::Split {
                split_ratio: 0.5,
                y_mode: YAxisMode::Raw,
            },
            ..Default::default()
        };
        let session = TimelineSession::new(SessionId(807), viewport);
        let mut snapshot = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();

        let apply_meta = |doc: &mut TimelineDoc, kind: KeyframeType| {
            let delta = EditDelta::new(
                doc,
                vec![EditOp::SetKeyTypes {
                    track,
                    entries: vec![(k0, kind)],
                }],
            );
            let EditOutcome::Changed(applied) = apply_delta(doc, &delta).unwrap() else {
                panic!("expected applied metadata edit");
            };
            assert!(
                applied
                    .receipt
                    .changes
                    .tracks
                    .iter()
                    .all(|t| t.mask == TrackChangeMask::KEY_METADATA)
            );
            applied
        };

        // Warm once with Breakdown.
        let a1 = apply_meta(&mut doc, KeyframeType::Breakdown);
        update_view_snapshot_with_changes(
            &mut doc,
            &session,
            &mut snapshot,
            [a1.receipt.change_scope()],
        )
        .unwrap();
        assert!(
            doc.curve_track(track)
                .unwrap()
                .envelope()
                .cached_full_bounds(1)
                .is_some(),
            "KEY_METADATA must not invalidate CurveEnvelopeTree"
        );

        let a2 = apply_meta(&mut doc, KeyframeType::Extreme);
        assert!(
            doc.curve_track(track)
                .unwrap()
                .envelope()
                .cached_full_bounds(1)
                .is_some(),
            "KEY_METADATA must not invalidate CurveEnvelopeTree"
        );
        let storage_before = snapshot.layer_revisions.storage;
        let segs_before = snapshot.curve_segments.clone();
        assert_zero("v0.8 KEY_METADATA in-place key type update", || {
            let update = update_view_snapshot_with_changes(
                &mut doc,
                &session,
                &mut snapshot,
                [a2.receipt.change_scope()],
            )
            .unwrap();
            assert!(!update.full_rebuild);
            assert!(!update.damage.contains(&ProjectionDamage::StorageRebased));
            assert_eq!(snapshot.layer_revisions.storage, storage_before);
            assert_eq!(snapshot.curve_segments, segs_before);
            assert_eq!(snapshot.dopesheet_keys[0].key_type(), KeyframeType::Extreme);
            assert_eq!(snapshot.graph_keys[0].key_type, KeyframeType::Extreme);
        });
    }

    #[test]
    fn v08_curve_sculpt_local_auto_push_pull_budget() {
        use dopesheet::interaction::CurveSculptMode;

        let mut doc = TimelineDoc::new(DocId(808));
        let curve = build_dense_curve_track(100_000, 100, Extrapolation::Hold);
        let key = curve.dense_to_key()[50_000];
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        let mut session = TimelineSession::new(SessionId(808), Viewport2D::default());
        session
            .begin_curve_sculpt(&mut doc, &[(track, key)], CurveSculptMode::PushPull)
            .unwrap();
        // Warm live sculpt mirror once.
        assert!(session.update_curve_sculpt(&mut doc, 1.25).unwrap());

        assert_zero("v0.8 CurveSculpt LocalAuto PushPull live", || {
            for factor in [1.5, 0.75, 1.2, 0.9, 1.35] {
                assert!(session.update_curve_sculpt(&mut doc, factor).unwrap());
            }
        });

        let mut history = HistoryStack::default();
        let stats = allocation_counter::measure(|| {
            let prepared = session
                .prepare_curve_sculpt_commit(&doc)
                .unwrap()
                .expect("sculpt should prepare edit");
            let applied = doc
                .publish_prepared(prepared)
                .unwrap()
                .into_inner()
                .unwrap();
            history.record(applied, "Curve sculpt").unwrap();
        });
        println!("v0.8 CurveSculpt commit_record: {} B", stats.bytes_total);
        assert!(stats.bytes_total < 64 * 1024, "{stats:?}");
    }

    #[test]
    fn v08_slip_and_slide_live_reflow_zero_alloc() {
        use dopesheet::interaction::EditToolMode;
        use dopesheet::model::ClipPlacementPolicy;
        use dopesheet::nle::RipplePreviewMode;
        use dopesheet::view::update_view_snapshot_detailed;

        let make_clip = |start: i64, dur: i64, src_in: i64, avail_end: i64| {
            let mut clip = Clip::new(
                TickRange::try_new(Tick(start), Tick(dur)).unwrap(),
                Tick(src_in),
                FrameRate::FPS_24,
                PayloadId(1),
            )
            .unwrap();
            clip.available_range = Some(TickRange::try_new(Tick::ZERO, Tick(avail_end)).unwrap());
            clip
        };

        let mut doc = TimelineDoc::new(DocId(809));
        let lane = doc
            .add_track(
                None,
                TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::StrictNonOverlapping)),
            )
            .unwrap();
        doc.add_clip(lane, make_clip(0, 2 * SEC, 0, 4 * SEC))
            .unwrap();
        doc.add_clip(lane, make_clip(2 * SEC, 2 * SEC, SEC, 4 * SEC))
            .unwrap();
        doc.add_clip(lane, make_clip(4 * SEC, 2 * SEC, SEC, 4 * SEC))
            .unwrap();

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (6 * SEC) as f64,
            canvas_px: (600., 200.),
            ..Default::default()
        };
        let mut session = TimelineSession::new(SessionId(809), viewport);
        session.profile.drag_threshold_px = 0.0;
        session.ripple_options.preview = RipplePreviewMode::LiveReflow;
        let mut snapshot = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
        let row_y = snapshot.visible_rows[0].row_y_px + snapshot.visible_rows[0].height_px * 0.5;
        let mid_x = 300.0_f32; // center of middle clip [2s, 4s) on 600px / 6s canvas

        for (mode, label) in [
            (EditToolMode::Slip, "v0.8 Slip LiveReflow preview"),
            (EditToolMode::Slide, "v0.8 Slide LiveReflow preview"),
        ] {
            session.tool_mode = mode;
            session
                .handle_input(
                    &mut doc,
                    TimelineInput::PointerDown {
                        pointer_px: (mid_x, row_y),
                        button: PointerButton::Primary,
                        modifiers: Modifiers::default(),
                    },
                )
                .unwrap();
            // Warm LiveReflow lease + snapshot once across two offsets.
            for dx in [15.0_f32, -15.0] {
                session
                    .handle_input(
                        &mut doc,
                        TimelineInput::PointerMove {
                            pointer_px: (mid_x + dx, row_y),
                            modifiers: Modifiers::default(),
                        },
                    )
                    .unwrap();
                update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
            }
            assert!(doc.preview().active_lease().is_some());
            if mode == EditToolMode::Slip {
                assert!(snapshot.clip_media_bounds_px.is_some());
            }

            assert_zero(label, || {
                for step in 0..12 {
                    let dx = if step % 2 == 0 { 20.0_f32 } else { -20.0 };
                    session
                        .handle_input(
                            &mut doc,
                            TimelineInput::PointerMove {
                                pointer_px: (mid_x + dx, row_y),
                                modifiers: Modifiers::default(),
                            },
                        )
                        .unwrap();
                    let update =
                        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
                    assert!(!update.full_rebuild);
                }
            });
            session.cancel_gesture(&mut doc).unwrap();
        }
    }

    #[test]
    fn v08_sample_motion_path_2d_zero_alloc() {
        use dopesheet::eval::{MotionPathSample, sample_motion_path_2d};

        let mut doc = TimelineDoc::new(DocId(810));
        let tx = doc
            .add_track(
                None,
                TrackKind::Curve(build_dense_curve_track(64, 4, Extrapolation::Hold)),
            )
            .unwrap();
        let ty = doc
            .add_track(
                None,
                TrackKind::Curve(build_dense_curve_track(64, 4, Extrapolation::Hold)),
            )
            .unwrap();
        let range = TickRange::try_new(Tick::ZERO, Tick(4 * SEC)).unwrap();
        let mut out: Vec<MotionPathSample> = Vec::new();
        sample_motion_path_2d(&doc, [tx, ty], range, 128, ReadView::Committed, &mut out).unwrap();
        assert_eq!(out.len(), 128);

        assert_zero("v0.8 sample_motion_path_2d buffer reuse", || {
            for _ in 0..16 {
                sample_motion_path_2d(&doc, [tx, ty], range, 128, ReadView::Committed, &mut out)
                    .unwrap();
                assert_eq!(out.len(), 128);
                assert!(out.iter().all(|s| s.position[0].is_finite()
                    && s.position[1].is_finite()
                    && s.speed.is_finite()));
                assert!(out.iter().any(|s| s.is_keyframe));
            }
        });
    }

    #[test]
    fn time_extend_live_update_zero_alloc() {
        use dopesheet::curve::QuatInterp;
        use dopesheet::interaction::{GestureKind, TimeExtendSide};
        use dopesheet::model::QuatTrack;

        let mut doc = TimelineDoc::new(DocId(811));
        let mut curve = CurveTrack::default();
        for (i, t) in [SEC, 2 * SEC, 3 * SEC, 4 * SEC].into_iter().enumerate() {
            curve
                .insert_key(CurveKey::new(Tick(t), i as f64, KeyTangent::default()))
                .unwrap();
        }
        let curve_t = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        let mut quat = QuatTrack::default();
        for t in [SEC, 2 * SEC, 3 * SEC, 4 * SEC] {
            quat.insert_key(Tick(t), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
                .unwrap();
        }
        let quat_t = doc.add_track(None, TrackKind::Quat(quat)).unwrap();

        let mut discrete = DiscreteTrack::default();
        for (i, t) in [SEC, 2 * SEC, 3 * SEC, 4 * SEC].into_iter().enumerate() {
            discrete
                .insert_key(Tick(t), PayloadId(i as u64 + 1))
                .unwrap();
        }
        let discrete_t = doc.add_track(None, TrackKind::Discrete(discrete)).unwrap();

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (6 * SEC) as f64,
            canvas_px: (800., 300.),
            ..Default::default()
        };
        let mut session = TimelineSession::new(SessionId(811), viewport);
        assert!(
            session
                .begin_time_extend(&mut doc, TimeExtendSide::Right, Tick(2 * SEC))
                .unwrap()
        );
        assert_eq!(session.active_gesture(), Some(GestureKind::TimeExtend));

        // Warm one live update so preview mirrors are at steady-state capacity.
        assert!(session.update_time_extend(&mut doc, SEC / 4).unwrap());

        assert_zero("v0.8 TimeExtend live update (Curve+Quat+Discrete)", || {
            for delta in [SEC / 2, -SEC / 4, SEC / 3, SEC / 8, -SEC / 8, SEC / 2] {
                assert!(session.update_time_extend(&mut doc, delta).unwrap());
                assert!(session.active_drag_feedback().is_some());
                let view = session.read_view();
                assert_eq!(
                    doc.resolve_curve_track(curve_t, view)
                        .unwrap()
                        .samples()
                        .times()[2],
                    Tick(3 * SEC + delta)
                );
                assert_eq!(
                    doc.resolve_quat_track(quat_t, view).unwrap().times()[2],
                    Tick(3 * SEC + delta)
                );
                assert_eq!(
                    doc.resolve_discrete_track(discrete_t, view)
                        .unwrap()
                        .times()[2],
                    Tick(3 * SEC + delta)
                );
            }
        });
        session.cancel_gesture(&mut doc).unwrap();
    }

    #[test]
    fn work_range_drag_zero_alloc() {
        use dopesheet::interaction::GestureKind;
        use dopesheet::view::update_view_snapshot_detailed;

        let mut doc = TimelineDoc::new(DocId(812));
        doc.add_track(
            None,
            TrackKind::Curve(build_dense_curve_track(8, 4, Extrapolation::Hold)),
        )
        .unwrap();

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (6 * SEC) as f64,
            canvas_px: (600., 240.),
            ..Default::default()
        };
        let mut session = TimelineSession::new(SessionId(812), viewport);
        session.profile.drag_threshold_px = 0.0;
        session.set_work_range(Some(TickRange::try_new(Tick(SEC), Tick(2 * SEC)).unwrap()));

        let mut snapshot = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
        let ribbon_y = session.viewport.layout.loop_bar_height_px() * 0.5;
        let static_before = snapshot.layer_revisions.static_content;

        // Phase 1: WorkRangeEdge drag (End edge starts at x = 300.0 px for [1s, 3s) on 600px/6s).
        session
            .handle_input(
                &mut doc,
                TimelineInput::PointerDown {
                    pointer_px: (300.0, ribbon_y),
                    button: PointerButton::Primary,
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        for x in [330.0_f32, 280.0] {
            session
                .handle_input(
                    &mut doc,
                    TimelineInput::PointerMove {
                        pointer_px: (x, ribbon_y),
                        modifiers: Modifiers::default(),
                    },
                )
                .unwrap();
            update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
        }
        assert_eq!(session.active_gesture(), Some(GestureKind::WorkRange));
        assert!(snapshot.work_range_x_px.is_some());

        assert_zero("v0.8 WorkRangeEdge live drag", || {
            for step in 0..16 {
                let x = if step % 2 == 0 { 360.0_f32 } else { 260.0 };
                session
                    .handle_input(
                        &mut doc,
                        TimelineInput::PointerMove {
                            pointer_px: (x, ribbon_y),
                            modifiers: Modifiers::default(),
                        },
                    )
                    .unwrap();
                let update =
                    update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
                assert!(!update.full_rebuild);
                assert!(update.layers.overlay);
                assert_eq!(snapshot.layer_revisions.static_content, static_before);
                let (_, end_x) = snapshot.work_range_x_px.unwrap();
                assert!((end_x - x).abs() < 1.0);
            }
        });
        session
            .handle_input(
                &mut doc,
                TimelineInput::PointerUp {
                    pointer_px: (300.0, ribbon_y),
                    button: PointerButton::Primary,
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();

        // Phase 2: WorkRangeBody slide drag (body center at x = 200.0 px).
        session
            .handle_input(
                &mut doc,
                TimelineInput::PointerDown {
                    pointer_px: (200.0, ribbon_y),
                    button: PointerButton::Primary,
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        for x in [230.0_f32, 180.0] {
            session
                .handle_input(
                    &mut doc,
                    TimelineInput::PointerMove {
                        pointer_px: (x, ribbon_y),
                        modifiers: Modifiers::default(),
                    },
                )
                .unwrap();
            update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
        }
        assert_eq!(session.active_gesture(), Some(GestureKind::WorkRange));

        assert_zero("v0.8 WorkRangeBody live slide", || {
            for step in 0..16 {
                let x = if step % 2 == 0 { 250.0_f32 } else { 170.0 };
                session
                    .handle_input(
                        &mut doc,
                        TimelineInput::PointerMove {
                            pointer_px: (x, ribbon_y),
                            modifiers: Modifiers::default(),
                        },
                    )
                    .unwrap();
                let update =
                    update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
                assert!(!update.full_rebuild);
                assert!(update.layers.overlay);
                assert_eq!(snapshot.layer_revisions.static_content, static_before);
                assert!(snapshot.work_range_x_px.is_some());
            }
        });
        session
            .handle_input(
                &mut doc,
                TimelineInput::PointerUp {
                    pointer_px: (200.0, ribbon_y),
                    button: PointerButton::Primary,
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
    }

    #[test]
    fn sticky_pinned_rows_scroll_and_hit_zero_alloc() {
        use dopesheet::interaction::HitTarget;
        use dopesheet::view::update_view_snapshot_detailed;

        let mut doc = TimelineDoc::new(DocId(813));
        let mut tracks = Vec::with_capacity(200);
        for i in 0..200_i64 {
            let mut curve = CurveTrack::default();
            for k in 1..=3_i64 {
                curve
                    .insert_key(CurveKey::new(
                        Tick(k * SEC),
                        (i % 10) as f64 * 0.2,
                        KeyTangent::default(),
                    ))
                    .unwrap();
            }
            tracks.push(doc.add_track(None, TrackKind::Curve(curve)).unwrap());
        }

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (4 * SEC) as f64,
            canvas_px: (800., 400.),
            mode: ViewMode::DopeSheet,
            ..Default::default()
        };
        let mut session = TimelineSession::new(SessionId(813), viewport);
        let pinned = [
            tracks[10],
            tracks[50],
            tracks[100],
            tracks[150],
            tracks[190],
        ];
        for track in pinned {
            assert!(session.toggle_pin_row(track));
        }

        let mut snapshot = TimelineViewSnapshot::default();
        let key_x = session.viewport.tick_to_x_f64(Tick(2 * SEC).into()) as f32;
        let empty_x = session.viewport.tick_to_x_f64(Tick(SEC / 2).into()) as f32;

        // Warm projection, sticky layout, and hit-test caches across multiple scroll offsets.
        for scroll in [0.0_f32, 600.0, 1800.0, 3000.0, 0.0] {
            session.viewport.scroll_y_px = scroll;
            update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
            let pinned_y =
                snapshot.visible_rows[2].row_y_px + snapshot.visible_rows[2].height_px * 0.5;
            let unpinned_row = snapshot
                .visible_rows
                .iter()
                .find(|r| !r.row_pinned)
                .unwrap();
            let unpinned_y = unpinned_row.row_y_px + unpinned_row.height_px * 0.5;
            let _ = session.hit_test_point(&doc, (key_x, pinned_y)).unwrap();
            let _ = session.hit_test_point(&doc, (empty_x, unpinned_y)).unwrap();
        }
        assert!(snapshot.pinned_rows_height_px > 0.0);

        assert_zero("v0.8 sticky pinned rows scroll + hit test", || {
            for scroll in [240.0_f32, 960.0, 1920.0, 3120.0, 720.0, 1440.0] {
                session.viewport.scroll_y_px = scroll;
                let update =
                    update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
                assert!(update.layers.rows);
                assert!(snapshot.pinned_rows_height_px > 0.0);
                for (i, &expected_track) in pinned.iter().enumerate() {
                    let row = snapshot.visible_rows[i];
                    assert!(row.row_pinned);
                    assert_eq!(row.track_id, expected_track);
                }

                // Hit-test both key and row body on a pinned row.
                let p_row = snapshot.visible_rows[2];
                let p_y = p_row.row_y_px + p_row.height_px * 0.5;
                assert!(matches!(
                    session.hit_test_point(&doc, (key_x, p_y)).unwrap(),
                    HitTarget::Key { track, .. } if track == pinned[2]
                ));
                assert_eq!(
                    session.hit_test_point(&doc, (empty_x, p_y)).unwrap(),
                    HitTarget::TrackRow { track: pinned[2] }
                );

                // Hit-test both key and row body on a scrolled unpinned row.
                let u_row = snapshot
                    .visible_rows
                    .iter()
                    .find(|r| !r.row_pinned)
                    .copied()
                    .unwrap();
                let u_y = u_row.row_y_px + u_row.height_px * 0.5;
                assert!(matches!(
                    session.hit_test_point(&doc, (key_x, u_y)).unwrap(),
                    HitTarget::Key { track, .. } if track == u_row.track_id
                ));
                assert_eq!(
                    session.hit_test_point(&doc, (empty_x, u_y)).unwrap(),
                    HitTarget::TrackRow {
                        track: u_row.track_id
                    }
                );
            }
        });
    }

    #[test]
    fn dual_ruler_projection_zero_alloc() {
        use dopesheet::time::ruler::RulerMode;
        use dopesheet::view::update_view_snapshot_detailed;

        let mut doc = TimelineDoc::new(DocId(814));
        doc.add_track(
            None,
            TrackKind::Curve(build_dense_curve_track(32, 4, Extrapolation::Hold)),
        )
        .unwrap();

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (4 * SEC) as f64,
            canvas_px: (1000., 320.),
            ruler_mode: RulerMode::Frames,
            secondary_ruler_mode: Some(RulerMode::Seconds),
            ..Default::default()
        };
        assert!(viewport.effective_ruler_height_px() > viewport.layout.ruler_height_px);

        let mut session = TimelineSession::new(SessionId(814), viewport);
        let mut snapshot = TimelineViewSnapshot::default();

        // Warm across varied zoom spans so both ruler_ticks and secondary_ruler_ticks reach peak cap.
        let states = [
            (Tick::ZERO, (4 * SEC) as f64),
            (Tick(SEC / 2), (2 * SEC) as f64),
            (Tick(SEC), SEC as f64),
            (Tick(SEC / 4), (6 * SEC) as f64),
            (Tick(3 * SEC / 2), (3 * SEC) as f64),
        ];
        for (t0, span) in states {
            session.viewport.time_min = t0.into();
            session.viewport.time_spanned = span;
            update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
            assert_ne!(snapshot.ruler_ticks.len(), 0);
            assert_ne!(snapshot.secondary_ruler_ticks.len(), 0);
        }

        assert_zero("v0.8 dual ruler pan + zoom projection", || {
            for _ in 0..4 {
                for (t0, span) in states {
                    session.viewport.time_min = t0.into();
                    session.viewport.time_spanned = span;
                    let update =
                        update_view_snapshot_detailed(&mut doc, &session, &mut snapshot).unwrap();
                    assert!(update.layers.ruler);
                    assert_ne!(snapshot.ruler_ticks.len(), 0);
                    assert_ne!(snapshot.secondary_ruler_ticks.len(), 0);
                }
            }
        });
    }

    #[test]
    fn graph_spatial_index_10k_curves_hover_zero_alloc_and_brute_force_parity() {
        use dopesheet::curve::{Interpolation, TangentMode};
        use dopesheet::interaction::HitTarget;

        let mut doc = TimelineDoc::new(DocId(815));
        let cubic = KeyTangent {
            in_dt: -(SEC as f64) * 0.25,
            in_dv: -0.15,
            out_dt: (SEC as f64) * 0.25,
            out_dv: 0.15,
            interpolation: Interpolation::CubicBezier,
            tangent_mode: TangentMode::Free,
            ..KeyTangent::default()
        };

        // 10,000 curves: mix visible curves across the [-2, 2] value range and offscreen Y-culled curves.
        for i in 0..10_000_usize {
            let mut curve = CurveTrack::default();
            let base = if i < 2_500 {
                -1.6 + (i % 64) as f64 * (3.2 / 63.0)
            } else {
                // Offscreen above/below viewport [-2.0, 2.0] to exercise Y-cull pruning.
                if i % 2 == 0 { 10.0 } else { -10.0 }
            };
            let amp = 0.2 + (i % 5) as f64 * 0.05;
            for k in 0..=4_i64 {
                let v = base + if k % 2 == 0 { -amp } else { amp };
                curve
                    .insert_key(CurveKey::new(Tick(k * SEC), v, cubic))
                    .unwrap();
            }
            let id = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
            // Populate CurveEnvelopeTree root bounds for Raw Y-culling.
            doc.query_curve_range_bounds(
                id,
                ReadView::Committed,
                Tick::ZERO.into(),
                Tick(4 * SEC).into(),
            )
            .unwrap()
            .unwrap();
        }

        let viewport = Viewport2D {
            time_min: Tick::ZERO.into(),
            time_spanned: (4 * SEC) as f64,
            value_min: -2.0,
            value_max: 2.0,
            canvas_px: (1000., 500.),
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Default::default()
        };
        let session = TimelineSession::new(SessionId(815), viewport);

        // Warm GraphSpatialIndex and row/geometry caches once.
        let _ = session.hit_test(&doc, (500.0, 250.0));

        // Build a probe grid covering keys (x = 250, 500, 750), curve mid-spans, and empty space.
        let mut probes = Vec::new();
        for xi in 0..8 {
            let x = 62.5 + xi as f32 * 125.0;
            for yi in 0..6 {
                let y = 60.0 + yi as f32 * 75.0;
                probes.push((x, y));
            }
        }
        // Add direct key and mid-span probes near track 0's values.
        probes.extend_from_slice(&[
            (250.0, 415.0),
            (375.0, 425.0),
            (500.0, 250.0),
            (625.0, 240.0),
            (750.0, 120.0),
            (125.0, 45.0),
        ]);

        // Bit-for-bit parity check between GraphSpatialIndex hit_test and hit_test_brute_force.
        let mut hit_keys = 0_usize;
        let mut hit_segments = 0_usize;
        for &pt in &probes {
            let indexed = session.hit_test(&doc, pt);
            let brute = session.hit_test_brute_force(&doc, pt);
            assert_eq!(
                indexed, brute,
                "GraphSpatialIndex mismatch at probe {pt:?}: indexed={indexed:?}, brute={brute:?}"
            );
            match indexed {
                HitTarget::Key { .. } => hit_keys += 1,
                HitTarget::CurveSegment { .. } => hit_segments += 1,
                _ => {}
            }
        }
        assert!(hit_keys > 0, "expected at least one Key hit in probe grid");
        assert!(
            hit_segments > 0,
            "expected at least one CurveSegment hit in probe grid"
        );

        // Steady-state 0 B hover sweep across all probes over 10,000 curves.
        assert_zero("v0.8 GraphSpatialIndex 10k curves hover sweep", || {
            for _ in 0..4 {
                for &pt in &probes {
                    let _ = session.hit_test(&doc, pt);
                }
            }
        });
    }
}
