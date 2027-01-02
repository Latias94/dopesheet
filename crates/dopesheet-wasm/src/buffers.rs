use super::{WasmStudio, abi::checked_u32};
use dopesheet::UpdatedLayers;
use js_sys::{Float32Array, Uint8Array, Uint32Array};
use wasm_bindgen::prelude::*;

// The patch list describes the payload buffers and never describes itself.
macro_rules! changed {
    ($layers:ident, metadata) => {
        false
    };
    ($layers:ident, $layer:ident) => {
        $layers.$layer
    };
}

// Each declaration ties one Rust buffer to its element count, stride, and copy API.
macro_rules! snapshot_buffers {
    ($($id:literal $layer:ident $field:ident: $element:ty, $array:ty, $stride:literal, $len:ident, $step:ident, $copy:ident;)*) => {
        #[derive(Debug, Default, PartialEq)]
        pub(super) struct SnapshotBuffers {
            $(pub(super) $field: Vec<$element>,)*
        }

        impl SnapshotBuffers {
            #[cfg(test)]
            pub(super) fn is_empty(&self) -> bool { true $(&& self.$field.is_empty())* }
            pub(super) fn clear(&mut self) { $(self.$field.clear();)* }

            #[cfg(test)]
            pub(super) fn clone_all(&self) -> Self {
                Self {
                    $($field: self.$field.clone(),)*
                }
            }

            #[cfg(test)]
            pub(super) fn apply_patches_from(&mut self, src: &Self) {
                for &[id, start, len, total] in src.dirty_ranges.as_chunks::<4>().0 {
                    let (start, len, total) = (start as usize, len as usize, total as usize);
                    match id {
                        $($id => {
                            self.$field.resize(total, Default::default());
                            self.$field[start..start + len]
                                .copy_from_slice(&src.$field[start..start + len]);
                        },)*
                        other => panic!("unknown buffer id {other}"),
                    }
                }
            }

            #[cfg(test)]
            pub(super) fn assert_payload_bit_eq(&self, other: &Self) {
                $(
                    if $id != 52 {
                        assert_eq!(
                            self.$field.len(),
                            other.$field.len(),
                            "buffer {} ({}) length mismatch",
                            $id,
                            stringify!($field)
                        );
                        for (idx, (a, b)) in self.$field.iter().zip(&other.$field).enumerate() {
                            assert_eq!(
                                BitEq::bits(*a),
                                BitEq::bits(*b),
                                "buffer {} ({}) element {idx} bit mismatch",
                                $id,
                                stringify!($field)
                            );
                        }
                    }
                )*
            }

            pub(super) fn begin_update(&mut self, layers: UpdatedLayers) {
                self.dirty_ranges.clear();
                $(if changed!(layers, $layer) { self.$field.clear(); })*
            }

            pub(super) fn record_replacements(&mut self, layers: UpdatedLayers) {
                $(if changed!(layers, $layer) {
                    let len = self.$field.len() as u32;
                    self.dirty_ranges.extend([$id, 0, len, len]);
                })*
            }
        }

        #[wasm_bindgen]
        impl WasmStudio {
            pub fn buffer_name(&self, id: f64) -> Option<String> {
                match checked_u32(id).ok()? {
                    $($id => Some(stringify!($field).to_owned()),)*
                    _ => None,
                }
            }

            /// Copy a checked element range to the prefix of a matching typed array.
            /// Invalid ranges, types and undersized destinations leave the array untouched.
            pub fn copy_range_into(&self, id: f64, start: f64, len: f64, dst: &JsValue) -> usize {
                let [Ok(id), Ok(start), Ok(len)] = [id, start, len].map(checked_u32) else {
                    return 0;
                };
                let (start, len) = (start as usize, len as usize);
                let Some(end) = start.checked_add(len) else { return 0 };
                match id {
                    $($id => {
                        let Some(source) = self.buffers.$field.get(start..end) else { return 0 };
                        let Some(array) = dst.dyn_ref::<$array>() else { return 0 };
                        if len > array.length() as usize { return 0; }
                        array.subarray(0, len as u32).copy_from(source);
                        len
                    },)*
                    _ => 0,
                }
            }

            $(
                /// Number of elements in this buffer from the last rebuild.
                pub fn $len(&self) -> usize { self.buffers.$field.len() }

                /// Number of elements per record.
                #[allow(clippy::unused_self)]
                pub fn $step(&self) -> usize { $stride }

                /// Copies into the destination prefix and returns the number of elements copied.
                /// An undersized destination is left untouched and returns zero.
                pub fn $copy(&self, dst: &$array) -> usize {
                    let source = &self.buffers.$field;
                    let len = source.len();
                    let capacity = dst.length() as usize;
                    if len == 0 || len > capacity {
                        return 0;
                    }
                    if len == capacity {
                        dst.copy_from(source);
                    } else {
                        dst.subarray(0, len as u32).copy_from(source);
                    }
                    len
                }
            )*
        }
    };
}

snapshot_buffers! {
    0 rows rows: f32, Float32Array, 2, rows_len, rows_stride, copy_rows_into;
    1 rows row_data: u32, Uint32Array, 8, row_data_len, row_data_stride, copy_row_data_into;
    2 rows track_names: u8, Uint8Array, 1, track_names_len, track_names_stride, copy_track_names_into;
    3 geometry keys_xy: f32, Float32Array, 2, keys_xy_len, keys_xy_stride, copy_keys_xy_into;
    4 geometry key_ids: u32, Uint32Array, 8, key_ids_len, key_ids_stride, copy_key_ids_into;
    5 geometry summary_keys: f32, Float32Array, 2, summary_keys_len, summary_keys_stride, copy_summary_keys_into;
    6 geometry summary_data: u32, Uint32Array, 6, summary_data_len, summary_data_stride, copy_summary_data_into;
    7 geometry density_spans: f32, Float32Array, 4, density_spans_len, density_spans_stride, copy_density_spans_into;
    8 geometry density_data: u32, Uint32Array, 3, density_data_len, density_data_stride, copy_density_data_into;
    9 curves curve_lines: f32, Float32Array, 8, curve_lines_len, curve_lines_stride, copy_curve_lines_into;
    10 curves curve_data: u32, Uint32Array, 6, curve_data_len, curve_data_stride, copy_curve_data_into;
    11 curves polyline_points: f32, Float32Array, 2, polyline_points_len, polyline_points_stride, copy_polyline_points_into;
    12 curves m4_strips: u32, Uint32Array, 4, m4_strips_len, m4_strips_stride, copy_m4_strips_into;
    13 curves m4_points: f32, Float32Array, 2, m4_points_len, m4_points_stride, copy_m4_points_into;
    14 curves graph_keys: f32, Float32Array, 2, graph_keys_len, graph_keys_stride, copy_graph_keys_into;
    15 curves graph_key_ids: u32, Uint32Array, 6, graph_key_ids_len, graph_key_ids_stride, copy_graph_key_ids_into;
    16 controls tangent_handles: f32, Float32Array, 4, tangent_handles_len, tangent_handles_stride, copy_tangent_handles_into;
    17 controls tangent_data: u32, Uint32Array, 6, tangent_data_len, tangent_data_stride, copy_tangent_data_into;
    18 geometry clips: f32, Float32Array, 4, clips_len, clips_stride, copy_clips_into;
    19 geometry clip_data: u32, Uint32Array, 12, clip_data_len, clip_data_stride, copy_clip_data_into;
    20 geometry clip_labels: u8, Uint8Array, 1, clip_labels_len, clip_labels_stride, copy_clip_labels_into;
    21 geometry media_segments: f32, Float32Array, 2, media_segments_len, media_segments_stride, copy_media_segments_into;
    22 geometry media_segment_data: u32, Uint32Array, 11, media_segment_data_len, media_segment_data_stride, copy_media_segment_data_into;
    23 geometry crossfades: f32, Float32Array, 4, crossfades_len, crossfades_stride, copy_crossfades_into;
    24 geometry crossfade_data: u32, Uint32Array, 5, crossfade_data_len, crossfade_data_stride, copy_crossfade_data_into;
    25 geometry markers: f32, Float32Array, 3, markers_len, markers_stride, copy_markers_into;
    26 geometry marker_data: u32, Uint32Array, 11, marker_data_len, marker_data_stride, copy_marker_data_into;
    27 geometry marker_labels: u8, Uint8Array, 1, marker_labels_len, marker_labels_stride, copy_marker_labels_into;
    28 ruler ruler_ticks: f32, Float32Array, 3, ruler_ticks_len, ruler_ticks_stride, copy_ruler_ticks_into;
    29 ruler ruler_data: u32, Uint32Array, 5, ruler_data_len, ruler_data_stride, copy_ruler_data_into;
    30 ruler ruler_labels: u8, Uint8Array, 1, ruler_labels_len, ruler_labels_stride, copy_ruler_labels_into;
    31 playhead playhead_x: f32, Float32Array, 1, playhead_x_len, playhead_x_stride, copy_playhead_x_into;
    32 overlay loop_range: f32, Float32Array, 2, loop_range_len, loop_range_stride, copy_loop_range_into;
    33 overlay snap_guides: f32, Float32Array, 1, snap_guides_len, snap_guides_stride, copy_snap_guides_into;
    34 overlay snap_guide_data: u32, Uint32Array, 3, snap_guide_data_len, snap_guide_data_stride, copy_snap_guide_data_into;
    35 overlay marquee_rect: f32, Float32Array, 4, marquee_rect_len, marquee_rect_stride, copy_marquee_rect_into;
    36 geometry crossfade_envelopes: u32, Uint32Array, 17, crossfade_envelopes_len, crossfade_envelopes_stride, copy_crossfade_envelopes_into;
    37 rows row_indices: u32, Uint32Array, 1, row_indices_len, row_indices_stride, copy_row_indices_into;
    38 rows row_content_y: f32, Float32Array, 1, row_content_y_len, row_content_y_stride, copy_row_content_y_into;
    39 overlay retime_cage: f32, Float32Array, 9, retime_cage_len, retime_cage_stride, copy_retime_cage_into;
    40 curves m4_spans: f32, Float32Array, 4, m4_spans_len, m4_spans_stride, copy_m4_spans_into;
    41 selection selected_rows: u32, Uint32Array, 1, selected_rows_len, selected_rows_stride, copy_selected_rows_into;
    42 selection selected_dopesheet_keys: u32, Uint32Array, 1, selected_dopesheet_keys_len, selected_dopesheet_keys_stride, copy_selected_dopesheet_keys_into;
    43 selection selected_clips: u32, Uint32Array, 1, selected_clips_len, selected_clips_stride, copy_selected_clips_into;
    44 selection selected_markers: u32, Uint32Array, 1, selected_markers_len, selected_markers_stride, copy_selected_markers_into;
    45 selection selected_curve_segments: u32, Uint32Array, 1, selected_curve_segments_len, selected_curve_segments_stride, copy_selected_curve_segments_into;
    46 selection selected_graph_keys: u32, Uint32Array, 1, selected_graph_keys_len, selected_graph_keys_stride, copy_selected_graph_keys_into;
    47 selection summary_selections: u32, Uint32Array, 2, summary_selections_len, summary_selections_stride, copy_summary_selections_into;
    48 controls dense_graph_keys: f32, Float32Array, 2, dense_graph_keys_len, dense_graph_keys_stride, copy_dense_graph_keys_into;
    49 controls dense_graph_key_ids: u32, Uint32Array, 6, dense_graph_key_ids_len, dense_graph_key_ids_stride, copy_dense_graph_key_ids_into;
    50 hover hover_target: u32, Uint32Array, 13, hover_target_len, hover_target_stride, copy_hover_target_into;
    51 curves curve_ranges: u32, Uint32Array, 14, curve_ranges_len, curve_ranges_stride, copy_curve_ranges_into;
    52 metadata dirty_ranges: u32, Uint32Array, 4, dirty_ranges_len, dirty_ranges_stride, copy_dirty_ranges_into;
    53 controls selected_dense_graph_keys: u32, Uint32Array, 1, selected_dense_graph_keys_len, selected_dense_graph_keys_stride, copy_selected_dense_graph_keys_into;
    54 geometry hold_spans: f32, Float32Array, 3, hold_spans_len, hold_spans_stride, copy_hold_spans_into;
    55 geometry hold_span_data: u32, Uint32Array, 7, hold_span_data_len, hold_span_data_stride, copy_hold_span_data_into;
    56 geometry clip_fades: f32, Float32Array, 8, clip_fades_len, clip_fades_stride, copy_clip_fades_into;
    57 geometry clip_fade_data: u32, Uint32Array, 2, clip_fade_data_len, clip_fade_data_stride, copy_clip_fade_data_into;
    58 curves curve_key_lod_alpha: u8, Uint8Array, 1, curve_key_lod_alpha_len, curve_key_lod_alpha_stride, copy_curve_key_lod_alpha_into;
    59 overlay ghost_keys: f32, Float32Array, 3, ghost_keys_len, ghost_keys_stride, copy_ghost_keys_into;
    60 overlay ghost_key_data: u32, Uint32Array, 6, ghost_key_data_len, ghost_key_data_stride, copy_ghost_key_data_into;
    61 overlay value_snap_guide: f32, Float32Array, 3, value_snap_guide_len, value_snap_guide_stride, copy_value_snap_guide_into;
    62 overlay loop_selection: f32, Float32Array, 3, loop_selection_len, loop_selection_stride, copy_loop_selection_into;
    63 overlay work_range: f32, Float32Array, 2, work_range_len, work_range_stride, copy_work_range_into;
    64 hover hover_time: f32, Float32Array, 1, hover_time_len, hover_time_stride, copy_hover_time_into;
    65 hover hover_time_data: u32, Uint32Array, 2, hover_time_data_len, hover_time_data_stride, copy_hover_time_data_into;
    66 overlay drag_feedback: f32, Float32Array, 6, drag_feedback_len, drag_feedback_stride, copy_drag_feedback_into;
    67 overlay drag_feedback_data: u32, Uint32Array, 6, drag_feedback_data_len, drag_feedback_data_stride, copy_drag_feedback_data_into;
}

#[cfg(test)]
trait BitEq: Copy {
    fn bits(self) -> u32;
}
#[cfg(test)]
impl BitEq for f32 {
    fn bits(self) -> u32 {
        self.to_bits()
    }
}
#[cfg(test)]
impl BitEq for u32 {
    fn bits(self) -> u32 {
        self
    }
}
#[cfg(test)]
impl BitEq for u8 {
    fn bits(self) -> u32 {
        u32::from(self)
    }
}

impl WasmStudio {
    /// Borrow the latest patches without copying. JS callers use the typed-array API.
    pub fn dirty_ranges(&self) -> &[u32] {
        &self.buffers.dirty_ranges
    }
    /// Borrow the visible curve ranges without copying.
    pub fn curve_ranges(&self) -> &[u32] {
        &self.buffers.curve_ranges
    }
}
