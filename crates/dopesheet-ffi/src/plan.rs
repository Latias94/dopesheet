use super::*;
use dopesheet_core::eval::{
    CompiledCurvePlan, CompiledGroupPlan, CompiledQuatPlan, EvalPolicy, GroupEvalRequest,
    LockEvalBehavior, MuteBehavior, PlaybackParams, PlaybackScratch, SoloActivation,
    SoloInheritance, SoloScope,
};
use dopesheet_core::id::ChannelGroupId;
use dopesheet_core::time::TickReal;

#[derive(Debug)]
pub struct DsCurvePlan(CompiledCurvePlan);

#[derive(Debug)]
pub struct DsQuatPlan(CompiledQuatPlan);

#[derive(Debug)]
pub struct DsGroupPlan(CompiledGroupPlan);

/// A semantic channel group identified by its own arena index and generation.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DsGroupEvalRequest {
    pub index: u32,
    pub generation: u32,
    pub weight: f64,
}

#[derive(Debug, Default)]
pub struct DsPlaybackScratch {
    player: PlaybackScratch,
    // Stage results so even uninitialized C output can be written atomically.
    output: Vec<f64>,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DsPlaybackRequirements {
    pub sources: usize,
    pub writes: usize,
    pub controls: usize,
    pub output_slots: usize,
    pub scratch_bytes: usize,
}

pub const DS_EVAL_PLAYBACK: u32 = 0;
pub const DS_EVAL_IGNORE_MUTE: u32 = 1;
pub const DS_EVAL_MUTE_SELF_ONLY: u32 = 2;
pub const DS_EVAL_IGNORE_SOLO: u32 = 4;
pub const DS_EVAL_DOCUMENT_SOLO: u32 = 8;
pub const DS_EVAL_SOLO_SELF_ONLY: u32 = 16;
pub const DS_EVAL_SOLO_FLAGGED: u32 = 32;
pub const DS_EVAL_EXCLUDE_LOCKED: u32 = 64;
pub const DS_EVAL_LOCK_ANCESTORS_ONLY: u32 = 128;
pub const DS_EVAL_RAW: u32 = DS_EVAL_IGNORE_MUTE | DS_EVAL_IGNORE_SOLO;

fn policy(flags: u32) -> Result<EvalPolicy> {
    let invalid = || Error::new(DS_STATUS_INVALID_ARGUMENT, "invalid evaluation flags");
    if flags > 0xff {
        return Err(invalid());
    }
    let mut policy = EvalPolicy::playback();
    policy.mute = match flags & (DS_EVAL_IGNORE_MUTE | DS_EVAL_MUTE_SELF_ONLY) {
        0 => policy.mute,
        DS_EVAL_IGNORE_MUTE => MuteBehavior::Ignore,
        DS_EVAL_MUTE_SELF_ONLY => MuteBehavior::SelfOnly,
        _ => return Err(invalid()),
    };
    policy.solo_scope = match flags & (DS_EVAL_IGNORE_SOLO | DS_EVAL_DOCUMENT_SOLO) {
        0 => policy.solo_scope,
        DS_EVAL_IGNORE_SOLO => SoloScope::Ignore,
        DS_EVAL_DOCUMENT_SOLO => SoloScope::Document,
        _ => return Err(invalid()),
    };
    policy.lock = match flags & (DS_EVAL_EXCLUDE_LOCKED | DS_EVAL_LOCK_ANCESTORS_ONLY) {
        0 => policy.lock,
        DS_EVAL_EXCLUDE_LOCKED => LockEvalBehavior::SelfAndAncestors,
        DS_EVAL_LOCK_ANCESTORS_ONLY => LockEvalBehavior::AncestorsOnly,
        _ => return Err(invalid()),
    };
    if flags & DS_EVAL_SOLO_SELF_ONLY != 0 {
        policy.solo_inheritance = SoloInheritance::SelfOnly;
    }
    if flags & DS_EVAL_SOLO_FLAGGED != 0 {
        policy.solo_activation = SoloActivation::Flagged;
    }
    Ok(policy)
}

/// # Safety
/// Borrow a live document and readable request array. Supply a disjoint writable result slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_curve_plan_compile_with_policy(
    doc: *const DsDoc,
    reqs: *const DsCurveEvalRequest,
    req_len: usize,
    output_slots: usize,
    flags: u32,
    out_plan: *mut *mut DsCurvePlan,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_plan, "out_plan")?;
        let policy = policy(flags)?;
        if output_slots != 0 {
            check_slot::<f64>(output_slots - 1)?;
        }
        // SAFETY: Caller keeps both inputs live and initialized for the shared borrow.
        let (doc, requests) = unsafe { (&(*doc).0, input_slice(reqs, req_len, "reqs")?) };
        let requests = curve_requests(requests)?;
        let plan = CompiledCurvePlan::compile_with_policy(doc, &requests, output_slots, policy)?;
        // SAFETY: The result slot is checked, writable and disjoint from the input.
        unsafe { out_plan.write(Box::into_raw(Box::new(DsCurvePlan(plan)))) };
        Ok(())
    })
}

/// Compiles quaternion writes in request order.
///
/// # Safety
/// Borrow a live document and readable request array. Supply a disjoint writable result slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_quat_plan_compile_with_policy(
    doc: *const DsDoc,
    reqs: *const DsQuatEvalRequest,
    req_len: usize,
    flags: u32,
    out_plan: *mut *mut DsQuatPlan,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_plan, "out_plan")?;
        let policy = policy(flags)?;
        // SAFETY: The checked document and request array are live and readable.
        let (doc, requests) = unsafe { (&(*doc).0, input_slice(reqs, req_len, "reqs")?) };
        let plan = CompiledQuatPlan::compile_with_policy(doc, &quat_requests(requests)?, policy)?;
        // SAFETY: The checked result slot is writable and disjoint from the inputs.
        unsafe { out_plan.write(Box::into_raw(Box::new(DsQuatPlan(plan)))) };
        Ok(())
    })
}

/// Compiles semantic channel groups into a packed sequence of components.
///
/// # Safety
/// Borrow a live document and readable request array. Supply a disjoint writable result slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_group_plan_compile_with_policy(
    doc: *const DsDoc,
    reqs: *const DsGroupEvalRequest,
    req_len: usize,
    flags: u32,
    out_plan: *mut *mut DsGroupPlan,
) -> DsStatus {
    error::status(|| {
        check_pointer(doc, "doc")?;
        check_pointer(out_plan, "out_plan")?;
        let policy = policy(flags)?;
        // SAFETY: The checked document and request array are live and readable.
        let (doc, requests) = unsafe { (&(*doc).0, input_slice(reqs, req_len, "reqs")?) };
        let requests: Vec<_> = requests
            .iter()
            .map(|req| GroupEvalRequest {
                group: ChannelGroupId::from_raw(req.index, req.generation),
                weight: req.weight,
            })
            .collect();
        let plan = CompiledGroupPlan::compile_with_policy(doc, &requests, policy)?;
        // SAFETY: The checked result slot is writable and disjoint from the inputs.
        unsafe { out_plan.write(Box::into_raw(Box::new(DsGroupPlan(plan)))) };
        Ok(())
    })
}

impl From<dopesheet_core::eval::PlaybackRequirements> for DsPlaybackRequirements {
    fn from(req: dopesheet_core::eval::PlaybackRequirements) -> Self {
        Self::with_width(req, 1)
    }
}

impl DsPlaybackRequirements {
    fn with_width(req: dopesheet_core::eval::PlaybackRequirements, width: usize) -> Self {
        Self {
            sources: req.sources,
            writes: req.writes,
            controls: req.controls,
            output_slots: req.output_slots,
            scratch_bytes: req.scratch_bytes.saturating_add(
                req.output_slots
                    .saturating_mul(width)
                    .saturating_mul(size_of::<f64>()),
            ),
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ds_playback_scratch_create() -> *mut DsPlaybackScratch {
    error::call(
        |_| ptr::null_mut(),
        || Ok(Box::into_raw(Box::<DsPlaybackScratch>::default())),
    )
}

pub(super) fn tick_real(floor_tick: i64, frac_u64: u64) -> TickReal {
    TickReal((i128::from(floor_tick) << 64) | i128::from(frac_u64))
}

impl DsPlaybackScratch {
    fn prepare(
        &mut self,
        req: dopesheet_core::eval::PlaybackRequirements,
        width: usize,
    ) -> Result<()> {
        self.player.prepare(&req)?;
        let len = req.output_slots.checked_mul(width).ok_or_else(|| {
            Error::new(DS_STATUS_CAPACITY_EXCEEDED, "output scratch size overflow")
        })?;
        self.output
            .try_reserve(len.saturating_sub(self.output.len()))
            .map_err(|_| Error::new(DS_STATUS_CAPACITY_EXCEEDED, "output scratch"))?;
        self.output.resize(len, 0.0);
        Ok(())
    }
}

impl DsCurvePlan {
    fn sample(
        &self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        player: &mut PlaybackScratch,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<()> {
        Ok(self.0.evaluate(doc, params, player, base, out)?)
    }
}

impl DsQuatPlan {
    fn sample(
        &self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        player: &mut PlaybackScratch,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<()> {
        out.copy_from_slice(base);
        let (quats, _) = out.as_chunks_mut::<4>();
        Ok(self.0.evaluate(doc, params, player, quats)?)
    }
}

impl DsGroupPlan {
    fn sample(
        &self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        player: &mut PlaybackScratch,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<()> {
        out.copy_from_slice(base);
        Ok(self.0.evaluate(doc, params, player, out)?)
    }
}

// Keep the same ownership, validation and staging rules for each opaque plan type.
macro_rules! plan_api {
    ($plan:ident, $width:literal, $requirements:ident, $prepare:ident, $evaluate:ident, $destroy:ident) => {
        /// # Safety
        /// Borrow a live plan and supply a disjoint writable requirements struct.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $requirements(
            plan: *const $plan,
            out: *mut DsPlaybackRequirements,
        ) -> DsStatus {
            error::status(|| {
                check_pointer(plan, "plan")?;
                check_pointer(out, "out")?;
                // SAFETY: The caller keeps the checked plan live and shared.
                let req = unsafe { &*plan }.0.requirements();
                let result = DsPlaybackRequirements::with_width(req, $width);
                // SAFETY: The checked result slot is writable and disjoint from the plan.
                unsafe { out.write(result) };
                Ok(())
            })
        }

        /// # Safety
        /// The scratch must be exclusive and the plan must remain live and shared.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $prepare(
            scratch: *mut DsPlaybackScratch,
            plan: *const $plan,
        ) -> DsStatus {
            error::status(|| {
                check_pointer(scratch, "scratch")?;
                check_pointer(plan, "plan")?;
                // SAFETY: The caller supplies distinct live handles with the stated access.
                let (scratch, plan) = unsafe { (&mut *scratch, &*plan) };
                scratch.prepare(plan.0.requirements(), $width)
            })
        }

        /// Evaluates at the signed floor tick plus the unsigned Q64.64 fractional limb.
        ///
        /// # Safety
        /// Borrow the plan and document shared and the scratch exclusively. Supply
        /// readable base and writable output ranges in doubles, disjoint from all
        /// handles and from each other unless they start at the same address.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $evaluate(
            plan: *const $plan,
            doc: *const DsDoc,
            scratch: *mut DsPlaybackScratch,
            floor_tick: i64,
            frac_u64: u64,
            base: *const f64,
            base_len: usize,
            out: *mut f64,
            out_len: usize,
        ) -> DsStatus {
            error::status(|| {
                check_pointer(plan, "plan")?;
                check_pointer(doc, "doc")?;
                check_pointer(scratch, "scratch")?;
                let in_place = check_buffers(base, base_len, out, out_len)?;
                // SAFETY: Caller keeps the checked handles live, with exclusive scratch access.
                let (plan, doc, scratch) = unsafe { (&*plan, &(*doc).0, &mut *scratch) };
                let len = base_len.min(out_len);
                // Compilation checks the largest slot against its element size.
                let active = plan.0.output_len() * $width;
                check_batch(plan.0.is_valid_for(doc), active, len)?;
                let output = scratch.output.get_mut(..active).ok_or_else(|| {
                    Error::new(
                        DS_STATUS_CAPACITY_EXCEEDED,
                        "prepare playback scratch first",
                    )
                })?;
                let params = PlaybackParams::new(tick_real(floor_tick, frac_u64));
                // SAFETY: The initialized input covers the active prefix. Its borrow ends before writes.
                let input = unsafe { input_slice(base, active, "base")? };
                plan.sample(doc, params, &mut scratch.player, input, output)?;
                if active != 0 {
                    // SAFETY: The checked output is writable and disjoint from Rust staging memory.
                    unsafe { out.copy_from_nonoverlapping(output.as_ptr(), active) };
                }
                if active < len && !in_place {
                    // SAFETY: Partial overlap was rejected and the tail lies inside both ranges.
                    unsafe {
                        out.add(active)
                            .copy_from_nonoverlapping(base.add(active), len - active)
                    };
                }
                Ok(())
            })
        }

        /// # Safety
        /// Pass null or transfer sole ownership of a live plan once all readers have finished.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $destroy(plan: *mut $plan) {
            error::call(
                |_| (),
                || {
                    if !plan.is_null() {
                        // SAFETY: Caller returns the unique allocation created at compilation.
                        drop(unsafe { Box::from_raw(plan) });
                    }
                    Ok(())
                },
            );
        }
    };
}

plan_api!(
    DsCurvePlan,
    1,
    ds_curve_plan_requirements,
    ds_playback_scratch_prepare,
    ds_curve_plan_evaluate_real,
    ds_curve_plan_destroy
);
plan_api!(
    DsQuatPlan,
    4,
    ds_quat_plan_requirements,
    ds_playback_scratch_prepare_quat,
    ds_quat_plan_evaluate_real,
    ds_quat_plan_destroy
);
plan_api!(
    DsGroupPlan,
    1,
    ds_group_plan_requirements,
    ds_playback_scratch_prepare_group,
    ds_group_plan_evaluate_real,
    ds_group_plan_destroy
);

/// # Safety
/// Keep the plan and document shared and the scratch exclusive. Buffers must be
/// disjoint from handles and readable (base) or writable (out) for slot_len doubles.
/// Identical buffers are allowed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_curve_plan_evaluate(
    plan: *const DsCurvePlan,
    doc: *const DsDoc,
    scratch: *mut DsPlaybackScratch,
    tick: i64,
    base: *const f64,
    out: *mut f64,
    slot_len: usize,
) -> DsStatus {
    // SAFETY: The caller provides the same handles and buffers as the real-time API.
    unsafe {
        ds_curve_plan_evaluate_real(plan, doc, scratch, tick, 0, base, slot_len, out, slot_len)
    }
}

/// # Safety
/// Pass null or return sole ownership of a live scratch handle exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_playback_scratch_destroy(scratch: *mut DsPlaybackScratch) {
    error::call(
        |_| (),
        || {
            if !scratch.is_null() {
                // SAFETY: Caller returns the unique allocation created by the constructor.
                drop(unsafe { Box::from_raw(scratch) });
            }
            Ok(())
        },
    );
}
