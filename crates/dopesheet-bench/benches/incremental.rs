#![forbid(unsafe_code)]

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use dopesheet::Tick;
use dopesheet::eval::{CompiledCurveBatch, CompiledCurvePlan, EvalPolicy, PlaybackParams};
use dopesheet::transaction::HistoryStack;
use dopesheet_bench::incremental::{
    GroupedRows, HoverScene, KeyDrag, NestedScene, Projection, TRIGGERS, playing_studio,
    prepared_scratch,
};
use dopesheet_bench::{SEC, build_batch_eval_scene};

fn playback(c: &mut Criterion) {
    let mut group = c.benchmark_group("playback/4096");
    let (doc, requests, base) = build_batch_eval_scene(4096, 4096, 8, false, false);
    let mut batch = CompiledCurveBatch::new();
    batch
        .compile_with_policy(&doc, &requests, base.len(), EvalPolicy::playback())
        .unwrap();
    let plan =
        CompiledCurvePlan::compile_with_policy(&doc, &requests, base.len(), EvalPolicy::playback())
            .unwrap();
    let mut scratch = prepared_scratch(&plan);
    let mut out = base.clone();
    let mut frame = 0;
    let mut next = || {
        frame = (frame + 1) % 100;
        Tick(frame * SEC / 60).into()
    };
    group.bench_function("compiled_batch", |b| {
        b.iter(|| {
            batch.evaluate(&doc, next(), &base, &mut out).unwrap();
            black_box(&out);
        });
    });
    group.bench_function("prepared_plan", |b| {
        b.iter(|| {
            plan.evaluate(
                &doc,
                PlaybackParams::new(next()),
                &mut scratch,
                &base,
                &mut out,
            )
            .unwrap();
            black_box(&out);
        });
    });
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let mut second = prepared_scratch(&plan);
    let mut other = base.clone();
    group.bench_function("shared_plan_2_readers", |b| {
        b.iter(|| {
            let first_time = next();
            let second_time = next();
            pool.join(
                || {
                    plan.evaluate(
                        &doc,
                        PlaybackParams::new(first_time),
                        &mut scratch,
                        &base,
                        &mut out,
                    )
                    .unwrap();
                },
                || {
                    plan.evaluate(
                        &doc,
                        PlaybackParams::new(second_time),
                        &mut second,
                        &base,
                        &mut other,
                    )
                    .unwrap();
                },
            );
            black_box((&out, &other));
        });
    });
}

// Each trigger mutates the same retained state. Exclude setup and teardown from the interval.
fn measure_updates<S, I, O>(
    count: u64,
    state: &mut S,
    mut prepare: impl FnMut(&mut S) -> I,
    mut update: impl FnMut(&mut S, &mut I) -> O,
) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..count {
        let mut input = prepare(state);
        let start = Instant::now();
        black_box(update(state, &mut input));
        elapsed += start.elapsed();
    }
    elapsed
}

fn editing(c: &mut Criterion) {
    let mut group = c.benchmark_group("edit/local_100k");
    let mut drag = KeyDrag::dense();
    let lease = drag.begin();
    let mut offset = 1;
    group.bench_function("live", |b| {
        b.iter(|| {
            offset = -offset;
            drag.live(lease, offset);
        });
    });
    let mut drag = KeyDrag::dense();
    group.bench_function("commit_record", |b| {
        b.iter_custom(|count| {
            measure_updates(
                count,
                &mut drag,
                |drag| {
                    let lease = drag.begin();
                    offset = -offset;
                    drag.live(lease, offset);
                    (lease, HistoryStack::default())
                },
                |drag, (lease, history)| drag.commit(*lease, history),
            )
        });
    });
}

fn projection(c: &mut Criterion) {
    let mut rows = GroupedRows::warm();
    c.bench_function("view/grouped_16384/rebuild", |b| b.iter(|| rows.rebuild()));
    let mut scroll = 0.;
    c.bench_function("view/grouped_16384/window", |b| {
        b.iter(|| {
            scroll = (scroll + 20.) % 320_000.;
            rows.window(black_box(scroll))
        });
    });
    let mut group = c.benchmark_group("view/incremental");
    for (trigger, name) in TRIGGERS {
        let mut scene = Projection::warm(trigger);
        group.bench_function(name, |b| {
            b.iter_custom(|count| {
                measure_updates(
                    count,
                    &mut scene,
                    |scene| scene.advance(trigger),
                    |scene, ()| scene.update(),
                )
            });
        });
    }
    let mut hover = HoverScene::warm();
    group.bench_function("hover_10k_curves_incremental", |b| {
        b.iter(|| black_box(hover.advance()));
    });
    let mut studio = playing_studio();
    group.bench_function("wasm_update_snapshot", |b| {
        b.iter_custom(|count| {
            measure_updates(
                count,
                &mut studio,
                |studio| {
                    studio.step_playback(1. / 60.).unwrap();
                },
                |studio, ()| studio.update_snapshot().unwrap(),
            )
        });
    });
}

fn nested(c: &mut Criterion) {
    let scene = NestedScene::build();
    let plan = scene.compile();
    let mut workspace = plan.workspace().unwrap();
    let mut out = [0.];
    let mut group = c.benchmark_group("subsequence/prepared");
    group.bench_function("curves", |b| {
        b.iter(|| {
            plan.evaluate_curves(Tick(SEC).into(), &[0.], &mut out, &mut workspace)
                .unwrap();
            black_box(out)
        });
    });
    group.bench_function("events", |b| {
        b.iter(|| {
            black_box(
                plan.sample_events(NestedScene::interval(), &mut workspace)
                    .unwrap(),
            )
            .len()
        });
    });
}

criterion_group!(benches, playback, editing, projection, nested);
criterion_main!(benches);
