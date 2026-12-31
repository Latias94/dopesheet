use super::WasmStudio;
use dopesheet::model::{TimelineDoc, TrackKind};
use dopesheet::{HistoryHeadId, Tick};
impl WasmStudio {
    pub(super) fn refresh_metrics(&mut self) {
        let doc = self.workspace.doc();
        if doc.history_head() != self.metrics.head {
            self.metrics = DocumentMetrics::read(doc);
        }
    }
}
#[derive(Debug)]
pub(super) struct DocumentMetrics {
    head: HistoryHeadId,
    pub(super) total_keys: usize,
    pub(super) max_track_keys: usize,
    pub(super) bounds: Option<(Tick, Tick)>,
}

impl DocumentMetrics {
    pub(super) fn read(doc: &TimelineDoc) -> Self {
        let mut metrics = Self {
            head: doc.history_head(),
            total_keys: 0,
            max_track_keys: 0,
            bounds: doc
                .content_bounds()
                .map(|b| (b.min.floor_tick(), b.max.floor_tick())),
        };
        for (_, track) in doc.tracks() {
            let times = match track.kind() {
                TrackKind::Curve(curve) => curve.times(),
                TrackKind::Quat(quat) => quat.times(),
                TrackKind::Discrete(discrete) => discrete.times(),
                TrackKind::Clip(_) | TrackKind::Marker(_) | TrackKind::Group => continue,
            };
            metrics.total_keys += times.len();
            metrics.max_track_keys = metrics.max_track_keys.max(times.len());
        }
        metrics
    }
}
