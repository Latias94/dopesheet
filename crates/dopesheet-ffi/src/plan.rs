use super::*;
use dopesheet_core::eval::{
    CompiledCurvePlan, EvalPolicy, LockEvalBehavior, MuteBehavior, PlaybackParams, PlaybackScratch,
    SoloActivation, SoloInheritance, SoloScope,
};

#[derive(Debug)]
pub struct DsCurvePlan(CompiledCurvePlan);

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

/// # Safety
/// Borrow a live plan and supply a disjoint writable requirements struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_curve_plan_requirements(
    plan: *const DsCurvePlan,
    out: *mut DsPlaybackRequirements,
) -> DsStatus {
    error::status(|| {
        check_pointer(plan, "plan")?;
        check_pointer(out, "out")?;
        // SAFETY: Caller holds the live shared plan throughout this call.
        let req = unsafe { &*plan }.0.requirements();
        let result = DsPlaybackRequirements::from(req);
        // SAFETY: The checked result struct is writable and disjoint from the plan.
        unsafe { out.write(result) };
        Ok(())
    })
}

impl From<dopesheet_core::eval::PlaybackRequirements> for DsPlaybackRequirements {
    fn from(req: dopesheet_core::eval::PlaybackRequirements) -> Self {
        Self {
            sources: req.sources,
            writes: req.writes,
            controls: req.controls,
            output_slots: req.output_slots,
            scratch_bytes: req
                .scratch_bytes
                .saturating_add(req.output_slots.saturating_mul(size_of::<f64>())),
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

/// # Safety
/// The scratch must be exclusive and the plan must remain live and shared.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_playback_scratch_prepare(
    scratch: *mut DsPlaybackScratch,
    plan: *const DsCurvePlan,
) -> DsStatus {
    error::status(|| {
        check_pointer(scratch, "scratch")?;
        check_pointer(plan, "plan")?;
        // SAFETY: The caller supplies distinct live handles with the stated access.
        let (scratch, plan) = unsafe { (&mut *scratch, &*plan) };
        let req = plan.0.requirements();
        scratch.player.prepare(&req)?;
        let additional = req.output_slots.saturating_sub(scratch.output.len());
        scratch
            .output
            .try_reserve(additional)
            .map_err(|_| Error::new(DS_STATUS_CAPACITY_EXCEEDED, "output scratch"))?;
        scratch.output.resize(req.output_slots, 0.0);
        Ok(())
    })
}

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
    error::status(|| {
        check_pointer(plan, "plan")?;
        check_pointer(doc, "doc")?;
        check_pointer(scratch, "scratch")?;
        buffers_are_in_place(base, out, slot_len)?;
        // SAFETY: Caller keeps the checked handles live, with exclusive scratch access.
        let (plan, doc, scratch) = unsafe { (&(*plan).0, &(*doc).0, &mut *scratch) };
        let slots = plan.requirements().output_slots;
        check_batch(plan.validate(doc).is_ok(), slots, slot_len)?;
        let output = scratch.output.get_mut(..slots).ok_or_else(|| {
            Error::new(
                DS_STATUS_CAPACITY_EXCEEDED,
                "prepare playback scratch first",
            )
        })?;
        // SAFETY: The checked base is initialized. Its borrow ends before the output write.
        let input = unsafe { input_slice(base, slots, "base")? };
        plan.evaluate(
            doc,
            PlaybackParams::new(Tick(tick).into()),
            &mut scratch.player,
            input,
            output,
        )?;
        if slots != 0 {
            // SAFETY: Rust-owned staging memory is disjoint from the checked output.
            unsafe { out.copy_from_nonoverlapping(output.as_ptr(), slots) };
        }
        if slots < slot_len && !ptr::eq(base, out) {
            // SAFETY: Partial overlap was rejected and the tail lies inside both ranges.
            unsafe {
                out.add(slots)
                    .copy_from_nonoverlapping(base.add(slots), slot_len - slots)
            };
        }
        Ok(())
    })
}

/// # Safety
/// Pass null or transfer sole ownership of a live plan once all readers have finished.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ds_curve_plan_destroy(plan: *mut DsCurvePlan) {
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
