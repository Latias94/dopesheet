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
            bounds: None,
        };
        let mut include = |min: Tick, max: Tick| {
            metrics.bounds = Some(
                metrics
                    .bounds
                    .map_or((min, max), |(a, b)| (a.min(min), b.max(max))),
            );
        };
        for (_, track) in doc.tracks() {
            let times = match track.kind() {
                TrackKind::Curve(curve) => curve.times(),
                TrackKind::Quat(quat) => quat.times(),
                TrackKind::Discrete(discrete) => discrete.times(),
                TrackKind::Clip(clips) => {
                    for range in clips
                        .clips()
                        .iter()
                        .filter_map(|&id| doc.clip(id)?.range().ok())
                    {
                        include(range.start(), range.end());
                    }
                    continue;
                }
                TrackKind::Marker(markers) => {
                    for range in markers
                        .markers()
                        .iter()
                        .filter_map(|&id| doc.marker(id).map(|marker| marker.range))
                    {
                        include(range.start(), range.end());
                    }
                    continue;
                }
                TrackKind::Group => continue,
            };
            metrics.total_keys += times.len();
            metrics.max_track_keys = metrics.max_track_keys.max(times.len());
            if let Some((&first, &last)) = times.first().zip(times.last()) {
                include(first, last);
            }
        }
        metrics
    }
}
