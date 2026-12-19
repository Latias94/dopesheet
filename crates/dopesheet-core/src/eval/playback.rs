//! Immutable publication bindings and per-player evaluation storage.

use super::{EvalPolicy, SoloScope, curve_eval::CachedSpan, rotation_eval::CachedQuatSpan};
use crate::{CoreError, PlanId, PublicationStamp, Result, TickReal, model::TimelineDoc};
use alloc::vec::Vec;

/// An exact read selection for one evaluation. Preview stamps expire on each
/// live update, even if the lease is still active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EvalReadView {
    #[default]
    Committed,
    #[cfg(feature = "edit")]
    Preview(crate::PreviewStamp),
}

impl EvalReadView {
    #[cfg(feature = "edit")]
    /// Resolves the active selection now. An absent active preview selects committed data.
    pub fn from_view(doc: &TimelineDoc, view: crate::model::preview::ReadView) -> Result<Self> {
        use crate::model::preview::ReadView;
        let lease = match view {
            ReadView::Committed => None,
            ReadView::ActivePreview => doc.preview().active_lease(),
            ReadView::Preview(lease) => {
                doc.validate_lease(lease)?;
                Some(lease)
            }
        };
        Ok(lease.map_or(Self::Committed, |lease| {
            Self::Preview(crate::PreviewStamp {
                lease,
                preview_seq: doc.preview_seq(),
            })
        }))
    }

    #[cfg(feature = "edit")]
    fn validate(self, doc: &TimelineDoc) -> Result<()> {
        if let Self::Preview(stamp) = self {
            doc.validate_lease(stamp.lease)?;
            if stamp.preview_seq != doc.preview_seq() {
                return Err(CoreError::InvalidLease { lease: stamp.lease });
            }
        }
        Ok(())
    }
}

/// Per-frame inputs. An optional weight slice replaces the compiled defaults in
/// original request order, before animated controls or rotation/group clamping.
#[derive(Clone, Copy, Debug)]
pub struct PlaybackParams<'a> {
    pub time: TickReal,
    pub view: EvalReadView,
    pub weights: Option<&'a [f64]>,
    /// An active solo in another plan of the host's sequence.
    pub sequence_solo: bool,
}

impl<'a> PlaybackParams<'a> {
    pub const fn new(time: TickReal) -> Self {
        Self {
            time,
            view: EvalReadView::Committed,
            weights: None,
            sequence_solo: false,
        }
    }

    #[must_use]
    pub const fn with_view(mut self, view: EvalReadView) -> Self {
        self.view = view;
        self
    }

    #[must_use]
    pub const fn with_weights(mut self, weights: &'a [f64]) -> Self {
        self.weights = Some(weights);
        self
    }

    pub(super) fn weight(self, index: usize, default: f64) -> f64 {
        self.weights.map_or(default, |weights| weights[index])
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Storage {
    #[default]
    Scalar,
    Quaternion,
}

/// Per-player buffer extents. Sources include distinct control curves. The byte
/// count covers the typed heap buffers for this plan, excluding allocator overhead.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PlaybackRequirements {
    pub sources: usize,
    pub writes: usize,
    pub controls: usize,
    pub output_slots: usize,
    pub scratch_bytes: usize,
    storage: Storage,
}

impl PlaybackRequirements {
    fn buffer_bytes<Span, Value>(sources: usize, writes: usize) -> usize {
        sources
            .saturating_mul(size_of::<Span>() + size_of::<Value>())
            .saturating_add(writes.saturating_mul(size_of::<f64>()))
    }

    pub(super) fn scalar(
        sources: usize,
        writes: usize,
        controls: usize,
        output_slots: usize,
    ) -> Self {
        Self {
            sources,
            writes,
            controls,
            output_slots,
            storage: Storage::Scalar,
            scratch_bytes: Self::buffer_bytes::<CachedSpan, f64>(sources, writes),
        }
    }

    pub(super) fn quaternion(sources: usize, writes: usize, output_slots: usize) -> Self {
        Self {
            sources,
            writes,
            controls: 0,
            output_slots,
            storage: Storage::Quaternion,
            scratch_bytes: Self::buffer_bytes::<CachedQuatSpan, [f64; 4]>(sources, writes),
        }
    }
}

/// Exclusive player state. Prepare once for each required storage family.
/// Switching plans preserves capacity and invalidates the previous span bindings.
#[derive(Clone, Debug, Default)]
pub struct PlaybackScratch {
    plan: Option<PlanId>,
    pub(super) spans: Vec<CachedSpan>,
    pub(super) values: Vec<f64>,
    pub(super) quat_spans: Vec<CachedQuatSpan>,
    pub(super) rotations: Vec<[f64; 4]>,
    pub(super) weights: Vec<f64>,
    pub(super) solo: bool,
}

impl PlaybackScratch {
    pub const fn new() -> Self {
        Self {
            plan: None,
            spans: Vec::new(),
            values: Vec::new(),
            quat_spans: Vec::new(),
            rotations: Vec::new(),
            weights: Vec::new(),
            solo: false,
        }
    }

    /// Reserves the typed buffers for a plan before playback. Preparing smaller
    /// plans retains prior capacity. Evaluation returns [`CoreError::CapacityExceeded`]
    /// if either source storage or weight storage is too small.
    pub fn prepare(&mut self, requirements: &PlaybackRequirements) -> Result<()> {
        fn grow<T: Copy>(buffer: &mut Vec<T>, count: usize, initial: T) -> Result<()> {
            if count > buffer.len() {
                buffer.try_reserve(count - buffer.len()).map_err(|_| {
                    CoreError::CapacityExceeded {
                        required: count,
                        available: buffer.capacity(),
                    }
                })?;
                buffer.resize(count, initial);
            }
            Ok(())
        }
        let count = requirements.sources;
        match requirements.storage {
            Storage::Scalar => {
                grow(&mut self.spans, count, CachedSpan::EMPTY)?;
                grow(&mut self.values, count, 0.0)?;
            }
            Storage::Quaternion => {
                grow(&mut self.quat_spans, count, CachedQuatSpan::EMPTY)?;
                grow(&mut self.rotations, count, [0.0; 4])?;
            }
        }
        grow(&mut self.weights, requirements.writes, 0.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PlanMeta {
    pub id: PlanId,
    pub stamp: PublicationStamp,
    pub policy: EvalPolicy,
    pub requirements: PlaybackRequirements,
    pub static_solo: bool,
}

impl PlanMeta {
    pub fn new(
        doc: &TimelineDoc,
        policy: EvalPolicy,
        requirements: PlaybackRequirements,
        static_solo: bool,
    ) -> Result<Self> {
        Ok(Self {
            id: PlanId::next()?,
            stamp: doc.publication_stamp(),
            policy,
            requirements,
            static_solo,
        })
    }

    pub const fn valid_for(self, doc: &TimelineDoc) -> bool {
        let stamp = self.stamp.document;
        stamp.instance_id.as_u64() == doc.instance_id().as_u64()
            && stamp.doc_id.0 == doc.doc_id().0
            && stamp.history_head.0 == doc.history_head().0
            && self.stamp.publish_rev == doc.publish_rev()
    }

    pub fn validate(self, doc: &TimelineDoc) -> Result<()> {
        self.stamp.validate(doc.publication_stamp())
    }

    pub fn bind(
        self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        scratch: &mut PlaybackScratch,
    ) -> Result<()> {
        let req = self.requirements;
        #[cfg(feature = "edit")]
        params.view.validate(doc)?;
        #[cfg(not(feature = "edit"))]
        let _ = doc;
        if let Some(weights) = params.weights {
            if weights.len() != req.writes {
                return Err(CoreError::InvariantViolation(
                    "expected one playback weight per request",
                ));
            }
            if weights.iter().any(|w| !w.is_finite()) {
                return Err(CoreError::NonFiniteOrOutOfDomain("playback weight"));
            }
        }
        let available = match req.storage {
            Storage::Scalar => scratch.spans.len().min(scratch.values.len()),
            Storage::Quaternion => scratch.quat_spans.len().min(scratch.rotations.len()),
        };
        check_capacity(req.sources, available)?;
        check_capacity(req.writes, scratch.weights.len())?;
        if scratch.plan != Some(self.id) {
            match req.storage {
                Storage::Scalar => scratch.spans[..req.sources].fill(CachedSpan::EMPTY),
                Storage::Quaternion => {
                    scratch.quat_spans[..req.sources].fill(CachedQuatSpan::EMPTY);
                }
            }
            scratch.plan = Some(self.id);
        }
        scratch.solo = self.static_solo
            || (self.policy.solo_scope == SoloScope::Sequence && params.sequence_solo);
        Ok(())
    }
}

pub(super) fn check_capacity(required: usize, available: usize) -> Result<()> {
    if available < required {
        return Err(CoreError::CapacityExceeded {
            required,
            available,
        });
    }
    Ok(())
}

// Only successful compilations expose a plan. Compatibility batches also
// retain the unbound storage after a failed recompile.
macro_rules! plan_accessors {
    () => {
        fn metadata(&self) -> Result<PlanMeta> {
            self.meta.ok_or(CoreError::InvariantViolation("batch is uncompiled"))
        }

        /// Verifies the document instance, history head and publication revision.
        pub fn validate(&self, doc: &TimelineDoc) -> Result<()> {
            self.metadata()?.validate(doc)
        }

        /// Clones share an identity. Each successful recompilation issues a fresh one.
        pub fn plan_id(&self) -> crate::PlanId {
            self.metadata().expect("compiled plan").id
        }

        pub fn publication_stamp(&self) -> crate::PublicationStamp {
            self.metadata().expect("compiled plan").stamp
        }

        pub fn policy(&self) -> EvalPolicy {
            self.metadata().expect("compiled plan").policy
        }

        /// Prepare each player's [`PlaybackScratch`] with these extents.
        pub fn requirements(&self) -> PlaybackRequirements {
            self.metadata().expect("compiled plan").requirements
        }

        pub const fn output_len(&self) -> usize {
            self.output_len
        }

        pub const fn is_valid_for(&self, doc: &TimelineDoc) -> bool {
            matches!(self.meta, Some(meta) if meta.valid_for(doc))
        }
    };
}
pub(super) use plan_accessors;
