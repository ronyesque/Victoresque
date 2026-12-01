//! Textures shaders write that the title's own code then reads on the CPU.
//! On the console the CPU and the GPU share memory, so what a compute pass
//! stores into a texture is in title memory for the CPU to read. Here it stays
//! in the texture's host copy. The title's ocean is one: its wave passes write
//! a 256x256 height map (R32_FLOAT) and a displacement map (R32G32_FLOAT), and
//! its CPU code samples both, which is what boats float on; it read memory
//! nothing had written (run rw1, `VICTORY_READ_WATCH=1`: about 30 places in
//! the title read those two kinds), and boats sank.
//!
//! For textures of the kinds in `VICTORY_TEXTURE_BACK` (comma-separated
//! `<width>x<height>f<format>`; unset or `1`: the four water formats found by
//! the upstream trace; `0`: none), a list in which shaders write one copies it
//! into a read-back buffer of ours when it closes, and once the list has run
//! the texels are tiled into the texture's title memory in the console's
//! layout, as the console's GPU would have left them.
//!
//! shortcut: by kind, not by texture: textures of those kinds the title never
//! reads are copied back too (about a megabyte per such list). The copy shows
//! what the list's last write left; a title read in between sees the frame
//! before, as it would before the console's GPU has run.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use crate::object::This;

/// The kinds copied back: (width, height, format).
fn kinds() -> &'static [(u64, u32, u32)] {
    static KINDS: OnceLock<Vec<(u64, u32, u32)>> = OnceLock::new();
    KINDS.get_or_init(|| {
        const DEFAULT: &str = "256x256f41,256x256f16,64x64f16,128x128f36";
        let list = match std::env::var("VICTORY_TEXTURE_BACK").as_deref() {
            Ok("1") | Err(_) => DEFAULT.to_owned(),
            Ok(spec) => spec.to_owned(),
        };
        let kinds: Vec<(u64, u32, u32)> = list
            .split(',')
            .filter_map(|k| {
                let (size, format) = k.trim().split_once('f')?;
                let (w, h) = size.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?, format.parse().ok()?))
            })
            .collect();
        if !kinds.is_empty() {
            tracing::info!(?kinds, "textures of these kinds that shaders write are copied back into title memory (VICTORY_TEXTURE_BACK)");
        }
        kinds
    })
}

/// Whether title texture `resource` is of a kind copied back.
pub(crate) fn wanted(resource: This) -> bool {
    let kinds = kinds();
    !kinds.is_empty()
        && crate::resource::texture_kind(resource).is_some_and(|k| kinds.contains(&k))
}

/// An outstanding write to a specific allocation. Mapping and resource
/// changes invalidate only the writes that could touch the replaced memory.
struct Ticket {
    owner: usize,
    at: usize,
    end: usize,
    valid: AtomicBool,
}

static TICKETS: Mutex<Vec<Weak<Ticket>>> = Mutex::new(Vec::new());
static TRACKING: AtomicBool = AtomicBool::new(false);
/// How many invalidations began: a ticket taken without the mapping lock is
/// good only if none began since its allocation was looked up
/// ([`track_unless_changed`]).
static GEN: AtomicU64 = AtomicU64::new(0);

fn track(owner: usize, at: usize, end: usize) -> Arc<Ticket> {
    let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    push(&mut tickets, owner, at, end)
}

/// [`track`] unless an invalidation began since [`GEN`] said `seen`: a change
/// of `[at, end)` then may have come before the ticket was there to be
/// invalidated.
fn track_unless_changed(seen: u64, owner: usize, at: usize, end: usize) -> Option<Arc<Ticket>> {
    let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    if GEN.load(Ordering::Acquire) != seen {
        return None;
    }
    Some(push(&mut tickets, owner, at, end))
}

fn push(tickets: &mut Vec<Weak<Ticket>>, owner: usize, at: usize, end: usize) -> Arc<Ticket> {
    let ticket = Arc::new(Ticket { owner, at, end, valid: AtomicBool::new(true) });
    tickets.retain(|weak| weak.strong_count() != 0);
    tickets.push(Arc::downgrade(&ticket));
    TRACKING.store(true, Ordering::Relaxed);
    ticket
}

fn invalidate(matches: impl Fn(&Ticket) -> bool) {
    GEN.fetch_add(1, Ordering::AcqRel);
    if !TRACKING.load(Ordering::Relaxed) {
        return;
    }
    TICKETS.lock().unwrap_or_else(|e| e.into_inner()).retain(|weak| {
        let Some(ticket) = weak.upgrade() else { return false };
        if matches(&ticket) {
            ticket.valid.store(false, Ordering::Release);
        }
        true
    });
}

pub(crate) fn released(owner: usize) {
    invalidate(|ticket| ticket.owner == owner);
}

pub(crate) fn replaced(at: usize) {
    invalidate(|ticket| ticket.at == at);
}

pub(crate) fn remapped(at: usize, len: usize) {
    let end = at.saturating_add(len);
    invalidate(|ticket| at < ticket.end && ticket.at < end);
}

pub(crate) struct Target {
    pub(crate) copy: Arc<crate::resource::HostTexture>,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Target {
    pub(crate) fn new(resource: This) -> Option<Self> {
        // Keep the host copy independently of the title's resource lifetime.
        let copy = crate::resource::host_copy(resource)?;
        let place = || {
            let (layout, at, size) = crate::resource::title_texture(resource)?;
            let end = at.checked_add(size).filter(|&end| at != 0 && end > at)?;
            Some((layout, at, end))
        };
        // The mapping lock only if an invalidation came between: it waits
        // behind every remapping title thread (about 50 ms a frame in the slow
        // stretches of the 2026-12-01 runs), and the recording waits on it.
        // The allocation is looked up in our own records, not title memory.
        let seen = GEN.load(Ordering::Acquire);
        let (layout, at, end) = place()?;
        if let Some(ticket) = track_unless_changed(seen, resource as usize, at, end) {
            return Some(Self { copy, layout, ticket });
        }
        let _mapping = crate::watch::title_memory_reading();
        let (layout, at, end) = place()?;
        let ticket = track(resource as usize, at, end);
        Some(Self { copy, layout, ticket })
    }

    pub(crate) fn owner(&self) -> usize { self.ticket.owner }
}

/// The readback resources and the allocation the pixels belong to.
pub(crate) struct Back {
    buffer: ID3D12Resource,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    mips: u32,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Back {
    pub(crate) fn range(&self) -> (usize, usize) {
        (self.ticket.at, self.ticket.end)
    }
}

/// Records a host copy from a texture already in COPY_SOURCE.
pub(crate) fn record(list: &ID3D12GraphicsCommandList, target: Target) -> Option<Back> {
    if !target.ticket.valid.load(Ordering::Acquire) {
        return None;
    }
    let host = crate::host::host()?;
    let texture = &target.copy.texture;
    // SAFETY: a live texture kept through the command list's state tracking.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels.max(1));
    let subresources = mips * u32::from(desc.DepthOrArraySize.max(1));
    let n = subresources as usize;
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n];
    let mut rows = vec![0u32; n];
    let mut total = 0u64;
    // SAFETY: out arrays of `n` entries.
    unsafe {
        host.device.GetCopyableFootprints(
            &desc,
            0,
            subresources,
            0,
            Some(footprints.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            None,
            Some(&mut total),
        )
    };
    // The last footprint's advertised extent can omit row-end padding.
    // The tiler reads a pitched slice, so the mapped buffer must include it.
    for (footprint, &rows) in footprints.iter().zip(&rows) {
        let format = footprint.Footprint;
        let pitched = u64::from(format.RowPitch)
            .checked_mul(u64::from(rows))?
            .checked_mul(u64::from(format.Depth))?;
        total = total.max(footprint.Offset.checked_add(pitched)?);
    }
    let buffer = host.read_back_buffer(total)?;
    for (i, footprint) in footprints.iter().enumerate() {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(&buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
        };
        // SAFETY: an open list; the texture is in the copy-source state.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
    Some(Back { buffer, footprints, rows, mips, layout: target.layout, ticket: target.ticket })
}

/// Once the lists have run, tile their texels back into the same title
/// allocations, one after another.
pub(crate) fn land(backs: &[&Back]) {
    for back in backs {
        land_one(back);
    }
}

/// Without the mapping lock, which waits behind every remapping title thread
/// (2026-12-01 runs: 43 ms a frame of the relay's 49 ms landing backs in the
/// slow stretches, the frames waiting on the relay). Every unmapping of title
/// memory invalidates the tickets of its whole view first, under [`TICKETS`]
/// (`watch::title_memory_unmapping`): the copy, under that lock with the
/// ticket valid, meets no change of these bytes, nor writes over another
/// allocation.
fn land_one(back: &Back) {
    use crate::phase2_prof::{span, t};
    static COPIED: AtomicU64 = AtomicU64::new(0);
    static STALE: AtomicU64 = AtomicU64::new(0);
    if !back.ticket.valid.load(Ordering::Acquire) {
        let skipped = STALE.fetch_add(1, Ordering::Relaxed) + 1;
        if skipped.is_power_of_two() {
            tracing::info!(skipped, "skipping texture readbacks whose title allocation changed");
        }
        return;
    }
    let (at, end) = back.range();
    let mut tiled = vec![0u8; end - at];
    {
        let _p2 = span(t::TB_READ);
        // Keep title bytes the subresources do not cover. A change of the
        // view's other bytes takes these away for its moment: again after it.
        let since = crate::watch::changes();
        if !(crate::host::read_into(at as *const u8, &mut tiled)
            || crate::watch::again_after_change(since, || crate::host::read_into(at as *const u8, &mut tiled)))
        {
            return;
        }
    }
    {
        let _p2 = span(t::TB_TILE);
        if !tile_into(back, &mut tiled) {
            return;
        }
    }
    let _ticket_guard = {
        let _p2 = span(t::TB_LOCK);
        TICKETS.lock().unwrap_or_else(|e| e.into_inner())
    };
    if !back.ticket.valid.load(Ordering::Acquire) {
        return;
    }
    let _p2 = span(t::TB_COPY);
    // Once: a change of mapping under way could be waiting for this lock.
    if !crate::host::copy_to_title_now(at as *mut u8, tiled.as_ptr(), tiled.len()) {
        crate::watch::lost("a texture read back", at, tiled.len());
        return;
    }
    let copied = COPIED.fetch_add(1, Ordering::Relaxed) + 1;
    if copied == 1 || copied.is_multiple_of(128) {
        tracing::info!(copied, bytes = tiled.len(), "texture readback landed");
    }
}

/// Tiles the texels `back`'s list copied into its read-back buffer over the
/// title bytes in `tiled`; false if they could not be.
fn tile_into(back: &Back, tiled: &mut [u8]) -> bool {
    let mut data = std::ptr::null_mut();
    // SAFETY: our read-back buffer, written by the list that has run.
    unsafe {
        if back.buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
            return false;
        }
    }
    let mut ok = true;
    for (i, (footprint, &rows)) in back.footprints.iter().zip(&back.rows).enumerate() {
        let (mip, slice) = (i as u32 % back.mips, i as u32 / back.mips);
        let f = footprint.Footprint;
        let pitch = f.RowPitch as usize;
        let len = pitch * rows as usize * f.Depth as usize;
        // SAFETY: the subresource's part of the mapped buffer.
        let linear = unsafe { std::slice::from_raw_parts(data.cast::<u8>().add(footprint.Offset as usize), len) };
        if let Err(e) = back.layout.tile(tiled, mip, slice, linear, pitch, pitch * rows as usize) {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(?e, mip, slice, "a texture copied back could not be tiled"));
            ok = false;
            break;
        }
    }
    // SAFETY: mapped above.
    unsafe { back.buffer.Unmap(0, None) };
    ok
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_ticket_is_taken_past_an_invalidation_it_did_not_see() {
        let seen = GEN.load(Ordering::Acquire);
        remapped(0x9000, 0x100);
        assert!(track_unless_changed(seen, 94, 0x6000, 0x7000).is_none());
        // Other tests invalidate meanwhile: one of a few tries gets through.
        let taken = (0..64).find_map(|_| track_unless_changed(GEN.load(Ordering::Acquire), 95, 0x6000, 0x7000));
        let ticket = taken.expect("a ticket with no invalidation between");
        remapped(0x6800, 0x10);
        assert!(!ticket.valid.load(Ordering::Acquire));
    }

    #[test]
    fn only_readbacks_for_changed_allocations_are_invalidated() {
        let first = track(91, 0x1000, 0x2000);
        let next = track(92, 0x2000, 0x3000);
        let far = track(93, 0x4000, 0x5000);

        remapped(0x0f00, 0x200);
        assert!(!first.valid.load(Ordering::Acquire));
        assert!(next.valid.load(Ordering::Acquire));
        replaced(0x2000);
        assert!(!next.valid.load(Ordering::Acquire));
        assert!(far.valid.load(Ordering::Acquire));

        released(93);
        assert!(!far.valid.load(Ordering::Acquire));
        assert!(track(94, 0x2000, 0x3000).valid.load(Ordering::Acquire));
    }
}
