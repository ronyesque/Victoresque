//! TB70: Bindless texture usage feedback (`VICTORY_BINDLESS_FEEDBACK=1`, off by default).
//!
//! Ported from `victory-memory-stack` patches 0009..0012:
//! - Shaders translated with `VICTORY_BINDLESS_FEEDBACK=1` store `1` into dword `index`
//!   of a 4 MiB raw UAV buffer placed at `feedback_slot = null_slot - 1`.
//! - Every `VICTORY_BINDLESS_FEEDBACK_EVERY` frames (default 4), a tiny pre-list copies
//!   the feedback buffer into a ring of 3 readback buffers and clears it.
//! - Once a readback fence lands, non-zero dwords stamp `LAST_READ[slot] = copy_frame`
//!   and immediately unpark any parked bindless slot that a shader just read.
//! - Pipeline library uses a separate file (`host-pipelines-feedback.bin`), never mixing
//!   with or invalidating the production cache.

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

#[cfg(windows)]
use windows::Win32::Graphics::Direct3D12::*;
#[cfg(windows)]
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS;

/// Maximum view-heap slots tracked (1,048,576 slots = 4 MiB buffer).
const MAX_SLOTS: usize = 1 << 20;
const BUF_BYTES: u64 = (MAX_SLOTS * 4) as u64;
const RING: usize = 3;

/// `VICTORY_BINDLESS_FEEDBACK=1` (off by default).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = std::env::var("VICTORY_BINDLESS_FEEDBACK").is_ok_and(|v| v.trim() == "1");
        if enabled {
            victory_shader::emit::set_bindless_feedback(true);
            STARTED_MS.store(crate::host::now_ms().max(1), Relaxed);
        }
        enabled
    })
}

/// Readback cadence in frames (`VICTORY_BINDLESS_FEEDBACK_EVERY`, default 4).
pub(crate) fn every_frames() -> u64 {
    static EVERY: OnceLock<u64> = OnceLock::new();
    *EVERY.get_or_init(|| {
        std::env::var("VICTORY_BINDLESS_FEEDBACK_EVERY")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(4)
            .clamp(1, 60)
    })
}

/// Bindless idle duration before eviction (`VICTORY_BINDLESS_IDLE_S`, default 60 s).
pub(crate) fn idle_ms() -> u64 {
    static IDLE: OnceLock<u64> = OnceLock::new();
    *IDLE.get_or_init(|| {
        std::env::var("VICTORY_BINDLESS_IDLE_S")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(60)
            .clamp(5, 600)
            * 1_000
    })
}

static STARTED_MS: AtomicU64 = AtomicU64::new(0);
static LAST_COPY_FRAME: AtomicU64 = AtomicU64::new(0);

/// Telemetry: [0] readbacks drained, [1] slots marked read, [2] slots unparked.
pub(crate) static STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Per-slot last frame read by any shader (stored as `(frame + 1) & 0x7fff_ffff`, 0 = never).
fn last_read() -> &'static [AtomicU32] {
    static SLOTS: OnceLock<Box<[AtomicU32]>> = OnceLock::new();
    SLOTS.get_or_init(|| (0..MAX_SLOTS).map(|_| AtomicU32::new(0)).collect::<Vec<_>>().into_boxed_slice())
}

/// Whether feedback has been active for at least [`idle_ms`].
pub(crate) fn covered_idle(now_ms: u64) -> bool {
    let start = STARTED_MS.load(Relaxed);
    start != 0 && now_ms.saturating_sub(start) >= idle_ms()
}

/// Whether bindless slot `index` has NOT been read since `cutoff_frame` (seen from `frame`).
pub(crate) fn slot_idle(index: u32, cutoff_frame: u64, frame: u64) -> bool {
    if !on() || (index as usize) >= MAX_SLOTS {
        return false;
    }
    let stamp = last_read()[index as usize].load(Relaxed);
    !crate::evict::seen_since(stamp, cutoff_frame, frame)
}

#[cfg(windows)]
struct RingSlot {
    readback: ID3D12Resource,
    ptr: *const u32,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: u64,
    frame: u64,
}

#[cfg(windows)]
// SAFETY: D3D12 objects + persistent readback pointer accessed only under `STATE` mutex.
unsafe impl Send for RingSlot {}

#[cfg(windows)]
struct FeedbackState {
    uav_buf: ID3D12Resource,
    zero_buf: ID3D12Resource,
    ring: Vec<RingSlot>,
    next: usize,
}

#[cfg(windows)]
unsafe impl Send for FeedbackState {}

#[cfg(windows)]
static STATE: Mutex<Option<FeedbackState>> = Mutex::new(None);

#[cfg(windows)]
fn ensure_state(device: &ID3D12Device) -> bool {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        return true;
    }
    let desc = |flags: D3D12_RESOURCE_FLAGS| D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: BUF_BYTES,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let make_buf = |ht: D3D12_HEAP_TYPE, st: D3D12_RESOURCE_STATES, flags: D3D12_RESOURCE_FLAGS| -> Option<ID3D12Resource> {
        let hp = D3D12_HEAP_PROPERTIES { Type: ht, ..Default::default() };
        let mut out: Option<ID3D12Resource> = None;
        unsafe { device.CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc(flags), st, None, &mut out).ok()? };
        out
    };
    let Some(uav_buf) = make_buf(D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) else {
        return false;
    };
    let Some(zero_buf) = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE) else {
        return false;
    };
    unsafe {
        let mut p = std::ptr::null_mut();
        if zero_buf.Map(0, None, Some(&mut p)).is_ok() {
            std::ptr::write_bytes(p as *mut u8, 0, BUF_BYTES as usize);
            zero_buf.Unmap(0, None);
        }
    }
    let mut ring = Vec::with_capacity(RING);
    for _ in 0..RING {
        let Some(rb) = make_buf(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE) else {
            return false;
        };
        let mut ptr = std::ptr::null_mut();
        if unsafe { rb.Map(0, None, Some(&mut ptr)) }.is_err() {
            return false;
        }
        let Ok(allocator) = (unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }) else {
            return false;
        };
        let Ok(list): Result<ID3D12GraphicsCommandList, _> = (unsafe {
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
        }) else {
            return false;
        };
        let _ = unsafe { list.Close() };
        ring.push(RingSlot {
            readback: rb,
            ptr: ptr as *const u32,
            allocator,
            list,
            fence: 0,
            frame: 0,
        });
    }
    *guard = Some(FeedbackState { uav_buf, zero_buf, ring, next: 0 });
    tracing::info!(every = every_frames(), idle_s = idle_ms() / 1000, "TB70: bindless usage feedback active");
    true
}

/// Writes the raw `R32_TYPELESS` UAV of the feedback buffer into `cpu_handle` (`feedback_slot`).
#[cfg(windows)]
pub(crate) fn install_uav(device: &ID3D12Device, cpu_handle: D3D12_CPU_DESCRIPTOR_HANDLE) {
    if !on() || !ensure_state(device) {
        return;
    }
    let guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(st) = guard.as_ref() else {
        return;
    };
    let mut uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        ..Default::default()
    };
    uav.Anonymous.Buffer = D3D12_BUFFER_UAV {
        FirstElement: 0,
        NumElements: MAX_SLOTS as u32,
        StructureByteStride: 0,
        CounterOffsetInBytes: 0,
        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
    };
    // SAFETY: valid device, live UAV buffer, valid descriptor handle.
    unsafe { device.CreateUnorderedAccessView(&st.uav_buf, None, Some(&uav), cpu_handle) };
}

/// Drains completed readbacks and, every [`every_frames`] frames, records a tiny
/// pre-list that copies and zeroes the feedback buffer.
#[cfg(windows)]
pub(crate) fn poll_and_record(
    device: &ID3D12Device,
    completed_fence: u64,
    next_fence: u64,
    frame: u64,
) -> Option<ID3D12CommandList> {
    if !on() || !ensure_state(device) {
        return None;
    }
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let st = guard.as_mut()?;

    // 1. Drain any completed readbacks.
    let stamps = last_read();
    for slot in &mut st.ring {
        if slot.fence != 0 && completed_fence >= slot.fence {
            let stamp = ((slot.frame as u32).wrapping_add(1)) & 0x7fff_ffff;
            let mut marked = 0u64;
            // Fast scan 2 dwords (u64) at a time: 99%+ of the 4 MiB buffer is zero.
            let words = unsafe { std::slice::from_raw_parts(slot.ptr as *const u64, MAX_SLOTS / 2) };
            for (i, &w) in words.iter().enumerate() {
                if w == 0 {
                    continue;
                }
                let base = i * 2;
                if (w as u32) != 0 {
                    stamps[base].store(stamp, Relaxed);
                    marked += 1;
                    if crate::descriptor::unpark_slot(base as u32) {
                        STATS[2].fetch_add(1, Relaxed);
                    }
                }
                if (w >> 32) != 0 {
                    stamps[base + 1].store(stamp, Relaxed);
                    marked += 1;
                    if crate::descriptor::unpark_slot((base + 1) as u32) {
                        STATS[2].fetch_add(1, Relaxed);
                    }
                }
            }
            STATS[0].fetch_add(1, Relaxed);
            STATS[1].fetch_add(marked, Relaxed);
            slot.fence = 0;
        }
    }

    // 2. Record a new copy+clear pre-list every `every_frames()` frames.
    let last = LAST_COPY_FRAME.load(Relaxed);
    if frame < last.saturating_add(every_frames()) {
        return None;
    }
    let idx = st.next;
    if st.ring[idx].fence != 0 {
        return None;
    }
    LAST_COPY_FRAME.store(frame, Relaxed);
    st.next = (idx + 1) % st.ring.len();
    let slot = &mut st.ring[idx];

    let barrier = |before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES| -> D3D12_RESOURCE_BARRIER {
        let mut b = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            ..Default::default()
        };
        b.Anonymous.Transition = std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
            pResource: std::mem::ManuallyDrop::new(Some(st.uav_buf.clone())),
            Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            StateBefore: before,
            StateAfter: after,
        });
        b
    };

    unsafe {
        slot.allocator.Reset().ok()?;
        slot.list.Reset(&slot.allocator, None).ok()?;
        let b1 = barrier(D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE);
        slot.list.ResourceBarrier(&[b1]);
        slot.list.CopyResource(&slot.readback, &st.uav_buf);
        let b2 = barrier(D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
        slot.list.ResourceBarrier(&[b2]);
        slot.list.CopyResource(&st.uav_buf, &st.zero_buf);
        let b3 = barrier(D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
        slot.list.ResourceBarrier(&[b3]);
        slot.list.Close().ok()?;
        slot.fence = next_fence;
        slot.frame = frame;
        windows::core::Interface::cast::<ID3D12CommandList>(&slot.list).ok()
    }
}
