//! Scratch: live heap bytes held after one cold `ready` (the memo), and peak.
#![allow(clippy::unwrap_used, clippy::disallowed_methods)]
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);
struct A;
unsafe impl GlobalAlloc for A {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let n = LIVE.fetch_add(l.size() as isize, Relaxed) + l.size() as isize;
        PEAK.fetch_max(n, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static G: A = A;
#[test]
#[ignore]
fn held() {
    use seeds::engine::{self, HiddenKindReq, ReadyReq};
    let mut b = seeds::quipu_backend::QuipuBackend::read_only(
        quipu::store::Store::open(&std::env::var("BENCH_DB").unwrap()).unwrap(), "urn:test:cpu-board");
    b.set_board_scope_only(true);
    b.set_read_memo(true);
    let ctx = seeds::backend::Ctx { now: "2026-12-25T00:00:00Z".into(), actor: "t".into(), prefix: "sd".into(), claims: Default::default() };
    for _ in 0..2 {
        let _ = b.store_mut();
        b.sync_read_memo().unwrap();
        let before = LIVE.load(Relaxed);
        PEAK.store(before, Relaxed);
        let req = ReadyReq::default();
        drop(engine::ready(&b, &ctx, &req, None).unwrap());
        engine::hidden_kind_count(&b, &HiddenKindReq::Ready(req, ctx.now.clone()), None).unwrap();
        println!("MEM held={} peak={}", LIVE.load(Relaxed) - before, PEAK.load(Relaxed) - before);
    }
}
