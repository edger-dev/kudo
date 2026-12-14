#![allow(clippy::unwrap_used, clippy::expect_used, reason = "benchmark example")]

use std::path::Path;
use std::time::{Duration, Instant};

use kudo_context::ContextStore;

fn p50_ms(mut samples: Vec<Duration>) -> f64 {
    samples.sort_unstable();
    samples[samples.len() / 2].as_secs_f64() * 1000.0
}

fn bench<F, R>(iters: usize, mut f: F) -> (f64, R)
where
    F: FnMut() -> R,
{
    let mut samples = Vec::with_capacity(iters);
    let mut last = None;
    for _ in 0..iters {
        let t0 = Instant::now();
        let r = f();
        samples.push(t0.elapsed());
        last = Some(r);
    }
    (p50_ms(samples), last.unwrap())
}

fn main() {
    let dir = Path::new("/home/yj/.local/state/kudo/contexts");
    let store = ContextStore::open(dir).unwrap();
    let now = jiff::Timestamp::now().as_second();

    let t0 = Instant::now();
    let contexts = store.contexts().unwrap();
    let cold_contexts_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let ctx = &contexts[0].id;
    let prefix = &ctx.0[..8];
    let iters = 21;

    let (warm_contexts_ms, _) = bench(iters, || store.contexts().unwrap());
    let (resolve_ms, _) = bench(iters, || store.resolve_context(prefix).unwrap());
    let (heads_ms, _) = bench(iters, || store.heads(ctx).unwrap());
    let (ready_ms, _) = bench(iters, || store.ready_count(ctx, now).unwrap());
    let (trace_ms, _) = bench(iters, || store.trace(ctx).unwrap());
    let (measures_ms, _) = bench(iters, || store.measures(ctx).unwrap());
    let (pending_mcp_ms, _) = bench(iters, || store.pending_mcp(now).unwrap());

    println!("contexts={} target_ctx={}", contexts.len(), prefix);
    println!("cold contexts()   : {cold_contexts_ms:>8.3} ms");
    println!("warm contexts()   : {warm_contexts_ms:>8.3} ms");
    println!("resolve_context() : {resolve_ms:>8.3} ms");
    println!("heads()           : {heads_ms:>8.3} ms");
    println!("ready_count()     : {ready_ms:>8.3} ms");
    println!("trace()           : {trace_ms:>8.3} ms");
    println!("measures()        : {measures_ms:>8.3} ms");
    println!("pending_mcp()     : {pending_mcp_ms:>8.3} ms");
}
