//! TB70: Slot-aware VRAM texture eviction (`VICTORY_SLOT_EVICT=1`, off by default).
//!
//! Ported from `victory-memory-stack` patches 0006 + 0007 (with the deadlock fix
//! built in: `resource::let_go_idle` drops the `textures()` mutex BEFORE calling
//! [`slot_evict`]), adapted to our fork's DXGI `video_memory()` and `HostHeap`.
//!
//! All state, hysteresis, frame-time ring, come-back cooldown, and statistics
//! live in this dedicated module to minimize merge surface with TB66 (`resource.rs`,
//! `pool.rs`, `pool/tb64.rs`).

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// A texture that came back within this window is counted as a bad victim.
const QUICK_RETURN_MS: u64 = 2_000;
/// A texture that came back is protected from re-eviction for 60 seconds.
const PROTECT_MS: u64 = 60_000;

/// Cumulative slot-eviction counters:
/// [0] evicted count, [1] evicted bytes, [2] slots reset,
/// [3] came back count, [4] came back within 2 s,
/// [5] parked bindless evictions, [6] given up (refcount/lock raced).
pub(crate) static SLOT_EVICT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Last sweep state:
/// [0] evicting (0/1), [1] kept because seen by a table,
/// [2] blocked by non-table/bindless slots, [3] idle candidates inspected.
pub(crate) static SLOT_STATE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Per-texture eviction history: `resource_ptr -> (evicted_ms, protected_until_ms)`.
static HISTORY: Mutex<Option<HashMap<usize, (u64, u64)>>> = Mutex::new(None);

/// `VICTORY_SLOT_EVICT=1` (off by default):
/// returns `Some((high_pct, low_pct, cap_bytes))`.
/// Defaults when enabled: high=60%, low=50% (tuned for RX 9060 8 GiB DXGI budget),
/// cap=256 MiB per sweep.
pub(crate) fn settings() -> Option<(u64, u64, u64)> {
    static S: std::sync::OnceLock<Option<(u64, u64, u64)>> = std::sync::OnceLock::new();
    *S.get_or_init(|| {
        let num = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<u64>().ok());
        std::env::var("VICTORY_SLOT_EVICT").is_ok_and(|v| v.trim() == "1").then(|| {
            let high = num("VICTORY_SLOT_EVICT_PERCENT").unwrap_or(60).clamp(40, 97);
            let low = num("VICTORY_SLOT_EVICT_LOW_PERCENT")
                .unwrap_or(high.saturating_sub(10))
                .clamp(30, high - 1);
            let cap = num("VICTORY_SLOT_EVICT_MB").unwrap_or(256).clamp(16, 2048) << 20;
            (high, low, cap)
        })
    })
}

pub(crate) fn on() -> bool {
    settings().is_some()
}

fn excess(budget: u64, used: u64, percent: u64) -> u64 {
    used.saturating_sub(budget / 100 * percent)
}

/// Two-line hysteresis planner (patch 0006):
/// starts above `high`% of `budget`, evicts up to `cap` bytes per sweep down
/// toward `low`% of `budget`, and stops once `used <= low`%.
pub(crate) fn slot_plan(evicting: bool, budget: u64, used: u64, high: u64, low: u64, cap: u64) -> (bool, u64) {
    if budget == 0 {
        return (false, 0);
    }
    if !evicting && used <= budget / 100 * high {
        return (false, 0);
    }
    match excess(budget, used, low) {
        0 => (false, 0),
        need => (true, need.min(cap)),
    }
}

/// Latest frame in `ring` `(frame, ms)` (oldest first) at or before `at_ms`.
pub(crate) fn frame_at(ring: &VecDeque<(u64, u64)>, at_ms: u64) -> Option<u64> {
    ring.iter().rev().find(|&&(_, ms)| ms <= at_ms).map(|&(frame, _)| frame)
}

/// Whether a 31-bit slot table stamp (`frame + 1` in bits 0..30; 0 = never)
/// is strictly after `cutoff`, seen from `frame` (wrap-safe, errs toward "used").
pub(crate) fn seen_since(stamp: u32, cutoff: u64, frame: u64) -> bool {
    const MASK: u32 = 0x7fff_ffff;
    let stamp = stamp & MASK;
    if stamp == 0 {
        return false;
    }
    let now = (frame as u32).wrapping_add(1) & MASK;
    let cut = (cutoff as u32).wrapping_add(1) & MASK;
    let age = now.wrapping_sub(stamp) & MASK;
    let limit = now.wrapping_sub(cut) & MASK;
    age < limit
}

/// Records that an evicted texture was recreated; protects it for [`PROTECT_MS`]
/// and tracks quick returns (< [`QUICK_RETURN_MS`]).
pub(crate) fn note_came_back(resource: usize) {
    if !on() {
        return;
    }
    let now = crate::host::now_ms();
    let mut map = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(h) = map.as_mut() else {
        return;
    };
    if let Some(entry) = h.get_mut(&resource) {
        if entry.0 != 0 {
            SLOT_EVICT[3].fetch_add(1, Relaxed);
            if now.saturating_sub(entry.0) <= QUICK_RETURN_MS {
                SLOT_EVICT[4].fetch_add(1, Relaxed);
            }
            entry.0 = 0;
            entry.1 = now.saturating_add(PROTECT_MS);
        }
    }
}

fn is_protected(resource: usize, now_ms: u64) -> bool {
    let map = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref()
        .and_then(|h| h.get(&resource))
        .is_some_and(|&(_, until)| now_ms < until)
}

fn note_evicted(resource: usize, now_ms: u64) {
    let mut map = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    map.get_or_insert_with(HashMap::new).insert(resource, (now_ms, 0));
}

/// Selects the oldest candidates whose cumulative bytes cover `need`.
fn oldest_covering(mut copies: Vec<(usize, u64, u64)>, need: u64) -> Vec<usize> {
    copies.sort_unstable_by_key(|&(_, age, _)| age);
    let mut out = Vec::new();
    let mut sum = 0u64;
    for (at, _, bytes) in copies {
        out.push(at);
        sum = sum.saturating_add(bytes);
        if sum >= need {
            break;
        }
    }
    out
}

/// Runs one slot-eviction pass from `resource::let_go_idle` **after** `textures()`
/// has been dropped (patch 0007 deadlock prevention).
#[cfg(windows)]
pub(crate) fn slot_evict(video: Option<[u64; 4]>, idle_ms: u64, idle_frames: u64) {
    let (Some((high, low, cap)), Some([budget, used, ..])) = (settings(), video) else {
        return;
    };
    static RING: Mutex<VecDeque<(u64, u64)>> = Mutex::new(VecDeque::new());
    let now_ms = crate::host::now_ms();
    let frame = crate::frame::current();
    let fb_on = crate::feedback::on();
    let fb_idle_ms = crate::feedback::idle_ms();

    let (cutoff, fb_cutoff) = {
        let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
        ring.push_back((frame, now_ms));
        while ring.len() > 120 {
            ring.pop_front();
        }
        let c = frame_at(&ring, now_ms.saturating_sub(idle_ms));
        let fc = if fb_on && crate::feedback::covered_idle(now_ms) {
            frame_at(&ring, now_ms.saturating_sub(fb_idle_ms))
        } else {
            None
        };
        (c, fc)
    };

    static EVICTING: AtomicBool = AtomicBool::new(false);
    let (evicting_now, need) = slot_plan(EVICTING.load(Relaxed), budget, used, high, low, cap);
    EVICTING.store(evicting_now, Relaxed);
    SLOT_STATE[0].store(u64::from(evicting_now), Relaxed);
    if need == 0 {
        return;
    }
    let Some(cutoff) = cutoff else {
        return;
    };

    // Collect idle candidate textures from `resource.rs` (takes & drops `textures()` internally).
    let (candidates, raws) = crate::resource::evict_candidates(idle_ms, idle_frames, now_ms, is_protected);
    if candidates.is_empty() {
        SLOT_STATE[3].store(0, Relaxed);
        return;
    }

    let (evictable, kept, blocked) = crate::descriptor::evictable_slots(&raws, frame, cutoff, fb_cutoff);
    SLOT_STATE[3].store(raws.len() as u64, Relaxed);
    SLOT_STATE[2].store(blocked, Relaxed);
    SLOT_STATE[1].store(kept, Relaxed);

    // Filter to evictable textures, enforcing patch 0010 for bindless-only copies:
    // a bindless copy must have lived at least `fb_idle_ms` before eviction.
    let mut eligible: Vec<(usize, u64, u64)> = Vec::new();
    for (at, used_stamp, bytes, fb_old_enough) in candidates {
        if let Some((_, bindless)) = evictable.get(&at) {
            if *bindless && !fb_old_enough {
                continue;
            }
            eligible.push((at, used_stamp & 0xffff_ffff, bytes));
        }
    }
    if eligible.is_empty() {
        return;
    }

    let (mut n, mut bytes_freed, mut slots_reset) = (0u64, 0u64, 0u64);
    for at in oldest_covering(eligible, need) {
        let Some((slots, bindless)) = evictable.get(&at) else {
            continue;
        };
        match crate::resource::evict_one(at, slots, *bindless, idle_ms, idle_frames) {
            Some((b, reset)) => {
                note_evicted(at, now_ms);
                n += 1;
                bytes_freed += b;
                slots_reset += reset;
                if *bindless {
                    SLOT_EVICT[5].fetch_add(1, Relaxed);
                }
            }
            None => {
                SLOT_EVICT[6].fetch_add(1, Relaxed);
            }
        }
    }
    if n > 0 {
        SLOT_EVICT[0].fetch_add(n, Relaxed);
        SLOT_EVICT[1].fetch_add(bytes_freed, Relaxed);
        SLOT_EVICT[2].fetch_add(slots_reset, Relaxed);
        tracing::info!(
            evicted = n,
            mb = bytes_freed >> 20,
            slots = slots_reset,
            vram_mb = used >> 20,
            budget_mb = budget >> 20,
            "TB70 slot_evict: freed idle texture host copies"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_eviction_starts_high_and_stops_low() {
        let (budget, high, low, cap) = (1000, 60, 50, 50);
        // Idle below/at high line: nothing.
        assert_eq!(slot_plan(false, budget, 550, high, low, cap), (false, 0));
        assert_eq!(slot_plan(false, budget, 600, high, low, cap), (false, 0));
        // Over high line: starts, capped toward low line.
        assert_eq!(slot_plan(false, budget, 700, high, low, cap), (true, 50));
        assert_eq!(slot_plan(false, budget, 610, high, low, cap), (true, 50));
        // Active between lines: continues down to low line.
        assert_eq!(slot_plan(true, budget, 550, high, low, cap), (true, 50));
        assert_eq!(slot_plan(true, budget, 520, high, low, cap), (true, 20));
        // At/below low line: stops and stays off until high line again.
        assert_eq!(slot_plan(true, budget, 500, high, low, cap), (false, 0));
        assert_eq!(slot_plan(false, budget, 590, high, low, cap), (false, 0));
    }

    #[test]
    fn the_frame_ring_says_the_frame_at_a_time_back() {
        let ring: VecDeque<(u64, u64)> = [(100, 1_000), (114, 2_000), (130, 3_000)].into();
        assert_eq!(frame_at(&ring, 2_500), Some(114));
        assert_eq!(frame_at(&ring, 3_000), Some(130));
        assert_eq!(frame_at(&ring, 999), None);
    }

    #[test]
    fn a_slot_seen_by_a_table_after_the_cutoff_is_seen_since() {
        let stamp = |frame: u64| (frame as u32).wrapping_add(1) & 0x7fff_ffff;
        assert!(seen_since(stamp(1_000), 900, 1_010));
        assert!(!seen_since(stamp(900), 900, 1_010));
        assert!(!seen_since(stamp(800), 900, 1_010));
        assert!(!seen_since(0, 900, 1_010));
        assert!(seen_since(stamp(1_000) | (1 << 31), 900, 1_010));
        let top = (1u64 << 31) - 3;
        assert!(seen_since(stamp(top + 5), top, top + 10));
        assert!(!seen_since(stamp(top - 1), top, top + 10));
    }

    /// Multi-threaded lock-order stress test (patch 0007 invariant):
    /// concurrent `resource::let_go_idle` / `evict_candidates` / `descriptor::evictable_slots`
    /// must never deadlock.
    #[test]
    fn tb70_slot_evict_lock_order_stress() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        let stop = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let s = stop.clone();
            handles.push(std::thread::spawn(move || {
                while !s.load(Relaxed) {
                    let (_c, raws) = crate::resource::evict_candidates(1000, 4, 10_000, |_, _| false);
                    let _ = crate::descriptor::evictable_slots(&raws, 100, 50, None);
                }
            }));
        }
        for _ in 0..4 {
            let s = stop.clone();
            handles.push(std::thread::spawn(move || {
                while !s.load(Relaxed) {
                    crate::resource::let_go_idle();
                }
            }));
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
        stop.store(true, Relaxed);
        for h in handles {
            h.join().expect("stress thread panicked");
        }
    }
}
